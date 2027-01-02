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

## Train a classifier from an external dataset

Use a writable copy of the distribution. Run the following from its root.
The H example uses xor (1,600 continuous XOR samples). Substitute rings for
xor to run I (10,000 samples in three rings). Both use the same editable
ReasonScript classifier with 16 hidden units and four trainable tensors.
J adds evidence checks to I. These are synthetic examples with separated
classes. Their scores do not predict performance on real data.

```sh
bin/reason-native run examples/classifier.rsn --model-dir rings --resource-root inputs --entry Prepare --inputs inputs/rings-train.json --allow-read --allow-write
bin/reason-native run examples/classifier.rsn --model-dir rings --resource-root inputs --entry Fit --inputs inputs/rings-start.json --allow-read --allow-write
bin/reason-native run examples/classifier.rsn --model-dir rings --resource-root inputs --entry Fit --inputs inputs/rings-resume.json --allow-read --allow-write
bin/reason-native run examples/classifier.rsn --model-dir rings --resource-root inputs --entry Evaluate --inputs inputs/rings-evaluate.json --allow-read
bin/reason-native run examples/classifier.rsn --model-dir rings --resource-root inputs --entry Predict --inputs inputs/rings-predict.json --allow-read
bin/reason-native run examples/classifier.rsn --model-dir rings --resource-root inputs --entry Assess --inputs inputs/assess.json --allow-read
```

For a fresh uninterrupted Fit use rings-train.json. Prepare is optional.
The CLI handles files, splitting, normalization and checkpoints. The source
defines the forward pass, shuffled mini-batches, cross-entropy, gradients,
SGD updates, metric formulas and evidence policy. Keep the Classifier module
and public function signatures when adapting the source.

- Use plain child names for dataset and model directory under a trusted
  resource root. Use a separate directory per model and one writer at a time.
  CSV uses numeric UTF-8 rows without headers or quotes, with the class last.
  JSON uses `{"features":[[1,2],[3,4],[5,6]],"labels":[0,1,0]}`.
  Each label is an integer from zero to classes minus one. Prepare writes
  dataset.rstensor as a rank-two f64 matrix in CSV column order. Copy it to
  the resource root and set dataset to its filename to reuse it.
- Supply 2–32 classes, 1–1024 finite features, up to one million rows,
  a nonnegative seed, positive learning_rate, epochs and batch_size.
  Split percentages must be positive integers totaling 100. Train and
  validation sizes round down. Test gets the remainder. All must be nonempty.
  Prepare returns original zero-based row IDs in partition order.
  Training means and population standard deviations apply to all partitions.
  Constant columns use a divisor of one.
- The split uses stream 0. Optional shuffle_labels permutes training labels
  alone with stream 1 for a negative control. Each epoch uses stream 2 plus
  the zero-based epoch and includes the final short batch. Fit reports
  training loss before and after the requested updates. Set max_steps to
  checkpoint early. Resume with resume true and epochs set to the total
  target. Keep the same source bytes, data values, order and training settings.
  current.json selects the latest complete generation. Prior generations
  remain on disk. Back them up or remove unused generations when idle.
  Checksums detect corruption. Use trusted checkpoints.
- Evaluate takes dataset and partition (validation or test). Use validation
  for development and reserve test for a frozen configuration. Confusion
  rows are actual classes, columns predicted classes. Undefined ratios use
  zero. Predict takes one or more raw feature vectors in rows and returns
  probabilities and class IDs. Assess takes one row. To confirm class 1
  add `{"subject":"sample","revision":1,"label":1,"positive":true,"id":"obs"}`
  to facts in assess.json. A matching negative fact overrides support.
  Missing support or confidence at most 0.5 leaves the decision UNKNOWN.
- Data is memory resident. Adapter ceilings are 64 MiB per dataset or tensor
  file, 8 MiB for inputs and 10 million elements per tensor. Runtime limits
  can be lower. Use --limits with a JSON file to restrict resources.
  VM limits apply per call, including each evaluation chunk. Use max_steps
  and resume when the update count exceeds the loop budget.

## Define and train a dense network

Work in a writable extracted distribution. All four examples use the same
CPU executable. K is linear. L, M and N have one, two and three hidden layers
respectively. Change the source path and use a fresh model directory per run.

```sh
bin/reason-native run digits/m.rsn --entry Fit --inputs digits/start.json --resource-root digits --model-dir example --allow-read --allow-write
bin/reason-native run digits/m.rsn --entry Fit --inputs digits/resume.json --resource-root digits --model-dir example --allow-read --allow-write
bin/reason-native run digits/m.rsn --entry Evaluate --inputs digits/validation.json --resource-root digits --model-dir example --allow-read
bin/reason-native run digits/m.rsn --entry Evaluate --inputs digits/test.json --resource-root digits --model-dir example --allow-read
bin/reason-native run digits/m.rsn --entry Predict --inputs digits/predict.json --resource-root digits --model-dir example --allow-read
bin/reason-native run digits/m.rsn --entry Assess --inputs digits/assess.json --resource-root digits --model-dir example --allow-read
```

Use digits/fit.json for an uninterrupted run. The distribution contains
Optical Recognition of Handwritten Digits by E. Alpaydin and C. Kaynak,
licensed under CC BY 4.0. See digits/NOTICE.txt for attribution, the UCI
source and checksums. Keep the official test set separate. The 3,823 training
rows include the validation subset. Test uses the other 1,797 rows only
after selection. Fit never needs the test file.

### Change the model without rebuilding

Copy digits/m.rsn. Edit the Layer records returned by the public
Classifier::Model function. This entry selects the native dense training
adapter. Model returns the architecture, the CPU Tensor store runs each
dense layer and its reverse pass, and the optional Assess function defines
the evidence policy. Each record declares a unique ASCII alphanumeric or
underscore name, input width, output width, activation and dropout.
Use 1–64 connected layers, 1–1024 input features, hidden widths up to 4096,
and at most two million scalar parameters within the execution budget.
Choose linear, relu, tanh, gelu, sigmoid or leaky_relu (slope 0.01).
The last layer must be linear with 2–32 outputs and zero dropout.
Dropout probabilities are in [0, 1) and apply only during training.
For a different dataset, change dataset in the input files and match the
input and output dimensions. CSV, JSON and rstensor use the formats above.

### Train and select

- Fit shuffles training rows by seed and epoch. validation_percent is an
  integer from 1 to 99. Only training rows determine means and scales.
  A positive scale_floor limits amplification of rare features. Constant
  columns use at least one. shuffle_labels permutes training targets only.
- Copy the optimizer object from fit.json. Select sgd, momentum, adam or adamw.
  beta1 controls momentum. Adam uses beta1 and beta2 in [0, 1) and positive
  epsilon. Nonzero decay requires adamw. clip bounds global gradient L2 norm.
  Zero disables clipping. The rate is multiplied by factor after each
  every_steps updates and each every_epochs full epochs. Set either interval
  to zero to disable it. Both schedules can be active.
- epochs is the total target (up to 10,000). max_steps limits one call.
  Use resume true with the same data, source and configuration. Each complete
  epoch adds training loss, last rate, validation loss and accuracy to history.
  patience counts consecutive epochs without an improvement greater than
  min_delta against the reference loss. Zero disables early stopping.
  The lowest validation loss always selects the best weights.
- Each successful Fit atomically publishes a classifier/2 generation with
  a manifest, current and best weights and two optimizer slots per parameter.
  Resume uses the latest cursor. Evaluate, Predict and Assess use the best
  completed epoch by default, or current weights before the first epoch or
  with latest true. Existing classifier/1 sources retain their original API.
- Predict returns probabilities, label, top_k class IDs, top-two margin and
  entropy in nats. The supplied Assess examples require confidence at least
  0.75, margin at least 0.4 and entropy at most 1.0. Otherwise they return
  UNKNOWN. Matching counterevidence overrides support after this check.
