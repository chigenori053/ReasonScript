#!/bin/sh
# Run from an empty writable directory. Only the compiler, host and sources
# are needed. No Python-generated requests or weights are used.
set -eu
compiler=$1
host=$2
sources=$3
printf '%s\n' '{"steps":32,"resume":false}' > train.json
printf '%s\n' '{"steps":0,"resume":true}' > reload.json
for model in linear multi mlp conv; do
    "$compiler" request "$sources/$model.rsn" --entry Fit --inputs train.json --allow-write > request.json
    "$host" request.json > "$model-train.json"
    mv prediction.rstensor expected.rstensor
    "$compiler" request "$sources/$model.rsn" --entry Fit --inputs reload.json --allow-read --allow-write > request.json
    "$host" request.json > "$model-reload.json"
    cmp expected.rstensor prediction.rstensor
done

printf '%s\n' '{"subject":"sample","revision":1,"facts":[{"subject":"sample","revision":1,"positive":true,"id":"fact"}]}' > evidence.json
"$compiler" request "$sources/mlp.rsn" --entry Decide --inputs evidence.json > request.json
"$host" request.json > decision.json
grep -q '"status":"VERIFIED"' decision.json

printf '%s\n' '{"subject":"sample","revision":1,"facts":[],"a":9.0,"b":0.2}' > sample.json
"$compiler" request "$sources/mlp.rsn" --entry Assess --inputs sample.json --allow-read > request.json
"$host" request.json > assessment.json
grep -q '"status":"UNKNOWN"' assessment.json
grep -q '"proposal":"class_zero"' assessment.json

# Optional fourth argument keeps older Tensor-only invocations usable.
if [ "$#" -ge 4 ]; then
    "$compiler" request "$4" --entry Summarize --inputs "$sources/graph-input.json" > request.json
    "$host" request.json > graph.json
    grep -q '"status":"VERIFIED"' graph.json
    grep -q '"proof_path":\["ab","bc"\]' graph.json
fi
