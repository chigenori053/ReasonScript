#!/bin/sh
# Run the extracted distribution from an empty working directory.
set -eu
root=$1
cli=$root/bin/reason-native
"$cli" doctor
for model in linear multi mlp conv; do
    "$cli" run "$root/examples/$model.rsn" --entry Fit --inputs "$root/inputs/train.json" --allow-write > "$model.json"
    mv prediction.rstensor expected.rstensor
    "$cli" run "$root/examples/$model.rsn" --entry Fit --inputs "$root/inputs/reload.json" --allow-read --allow-write > reload.json
    cmp expected.rstensor prediction.rstensor
done
"$cli" run "$root/examples/graph.rsn" --entry Summarize --inputs "$root/inputs/graph-input.json" > graph.json
"$cli" run "$root/examples/mlp.rsn" --entry Decide --inputs "$root/inputs/evidence.json" > decision.json
"$cli" run "$root/examples/mlp.rsn" --entry Assess --inputs "$root/inputs/query.json" --allow-read > assessment.json
grep -q '"proof_path":\["ab","bc"\]' graph.json
grep -q '"status":"VERIFIED"' decision.json
grep -q '"status":"UNKNOWN"' assessment.json
grep -q '"proposal":"class_zero"' assessment.json
