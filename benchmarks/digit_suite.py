"""Frozen external-test protocol. Pass the binary and the packaged digits folder."""
import argparse
import json
import math
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time


def check_metrics(report, labels):
    assert report["ids"] == list(range(len(labels)))
    predicted = report["predictions"]
    assert len(predicted) == len(labels)
    pairs = list(zip(labels, predicted))
    matrix = [[pairs.count((a, b)) for b in range(10)] for a in range(10)]
    assert report["confusion"] == matrix
    scores = []
    for k in range(10):
        tp = matrix[k][k]
        precision = tp / max(1, predicted.count(k))
        recall = tp / max(1, labels.count(k))
        score = 2*precision*recall/(precision+recall) if tp else 0
        scores.append(score)
        for key, val in zip(("precision", "recall", "f1"), (precision, recall, score)):
            assert abs(report[key][k] - val) < 1e-9
    assert abs(report["macro_f1"] - sum(scores)/10) < 1e-9
    assert abs(report["accuracy"] - sum(a == b for a, b in pairs)/len(labels)) < 1e-9


def run(binary, folder, work, name, seed, control):
    """Only the training file is present during fitting."""
    shutil.copyfile(folder / "train.csv", work / "train.csv")
    cfg = json.loads((folder / "fit.json").read_bytes())
    cfg["config"].update(seed=seed, shuffle_labels=control)

    def call(entry, inputs):
        (work / "args.json").write_text(json.dumps(inputs))
        args = [binary, "run", folder / f"{name}.rsn", "--model-dir", "model",
                "--entry", entry, "--inputs", "args.json", "--allow-read"]
        if entry == "Fit":
            args.append("--allow-write")
        result = json.loads(subprocess.check_output(args, env=dict(os.environ, PATH=""), cwd=work))
        assert result["ok"]
        return result["result"]

    start = time.perf_counter()
    fit = call("Fit", cfg)
    seconds = time.perf_counter()-start
    assert (fit["train"], fit["validation"]) == (3440, 383)
    assert len(fit["parameters"]) == 2 * ("klmn".index(name)+1)
    history = fit["history"]
    best = min(history, key=lambda r: r["validation_loss"])
    assert fit["best_epoch"] == best["epoch"]
    validation = call("Evaluate", dict(dataset="train.csv", partition="validation"))
    assert abs(validation["loss"]-best["validation_loss"]) < 1e-9
    shutil.copyfile(folder / "test.csv", work / "test.csv")
    report = call("Evaluate", dict(dataset="test.csv", partition="test"))
    labels = [int(r.split(",")[-1]) for r in (work/"test.csv").read_text().splitlines()]
    assert len(labels) == 1797
    check_metrics(report, labels)
    loss = [history[i]["training_loss"] for i in (0, -1)]
    print(json.dumps(dict(model=name, seed=seed, shuffled=control, seconds=seconds,
                          rows_per_second=fit["train"]*len(history)/seconds, loss=loss,
                          best=best, epochs=len(history), accuracy=report["accuracy"],
                          macro_f1=report["macro_f1"])), flush=True)
    if not control:
        assert loss[0] > loss[1]
        assert report["accuracy"] >= (0.9 if name=="k" else 0.95)
        assert name=="k" or report["macro_f1"] >= 0.95
        sample = json.loads((folder / "assess.json").read_bytes())
        prediction = call("Predict", dict(rows=sample["rows"], k=3))["predictions"][0]
        p = prediction["probabilities"]
        order = sorted(range(10), key=lambda i: -p[i])
        assert order[:3] == prediction["top_k"] and abs(sum(p)-1)<1e-9
        assert abs(p[order[0]]-p[order[1]]-prediction["margin"])<1e-9
        assert abs(prediction["entropy"]+sum(v*math.log(v) for v in p if v))<1e-9
        fact = dict(subject="sample", revision=1, label=order[0], positive=True, id="observation")
        for facts, expected in [([], "UNKNOWN"), ([dict(fact, revision=0)], "UNKNOWN"),
                                ([fact], "VERIFIED"), ([fact, dict(fact, positive=False)], "CONTRADICTED")]:
            status = call("Assess", dict(sample, facts=facts))["predictions"][0]["status"]
            if p[order[0]] < 0.75 or prediction["entropy"] > 1:
                expected = "UNKNOWN"
            assert status == expected
    return report["accuracy"]


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("folder", type=Path)
    options = parser.parse_args()
    for model in "klmn":
        for seed in (11, 29, 47):
            results = []
            for control in (False, True):
                with tempfile.TemporaryDirectory() as tmp:
                    results.append(run(options.binary.resolve(), options.folder.resolve(),
                                       Path(tmp), model, seed, control))
            assert results[0]-results[1] >= 0.50
