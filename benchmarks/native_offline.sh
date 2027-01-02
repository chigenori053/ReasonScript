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
for case_name in xor rings; do
    cp "$root/inputs/$case_name.csv" .
    classifier() {
        "$cli" run "$root/examples/classifier.rsn" --model-dir "$case_name" --allow-read \
            --entry "$1" --inputs "$root/inputs/$2.json" ${3:+"$3"} > "$1.json"
        grep -q '"ok":true' "$1.json"
    }
    classifier Fit "$case_name-start" --allow-write
    classifier Fit "$case_name-resume" --allow-write
    classifier Evaluate "$case_name-evaluate"
    classifier Predict "$case_name-predict"
done
classifier Assess assess
grep -q '"status":"UNKNOWN"' Assess.json
cp "$root/digits/train.csv" .
cp "$root/digits/test.csv" .
digits() {
    "$cli" run "$root/digits/m.rsn" --model-dir digits --allow-read \
        --entry "$1" --inputs "$root/digits/$2.json" ${3:+"$3"} > "$1.json"
    grep -q '"ok":true' "$1.json"
}
digits Fit start --allow-write
digits Fit resume --allow-write
digits Evaluate test
digits Predict predict
digits Assess assess
grep -q '"status":"UNKNOWN"' Assess.json
