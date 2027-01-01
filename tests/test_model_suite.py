"""End-to-end CPU contracts. Each execute call starts a new Rust host."""
import json
import subprocess
import sys

import pytest

from benchmarks.model_suite import HERE, SOURCES, TRAINABLE, compile_model, execute, graph_input, observation, weights


@pytest.fixture(autouse=True)
def cpu_host(native_runtime_host, monkeypatch):
    monkeypatch.setenv("REASONSCRIPT_GPU", "0")
    monkeypatch.setenv("REASONSCRIPT_NUMERIC_MODE", "compat-reference")
    monkeypatch.delenv("REASONSCRIPT_TENSOR_SAVE_F16", raising=False)


@pytest.mark.parametrize("name", TRAINABLE)
def test_fit_reload_and_resume(name, tmp_path):
    ir = compile_model(name)

    def fit(directory, steps, resume=False):
        prediction = directory / "prediction.rstensor"
        prediction.unlink(missing_ok=True)
        scores, _ = execute(ir, directory, "Fit", dict(steps=steps, resume=resume))
        return scores, prediction.read_bytes(), weights(directory)

    initial, _, empty = fit(tmp_path, 0)
    assert not empty
    full = fit(tmp_path, 32)
    (loss, score), prediction, saved = full
    assert prediction and saved and all(saved.values())
    assert 0 <= loss < initial[0]
    if name == "linear":
        assert 0 <= score <= 0.01
    else:
        assert 0.70 <= score <= 1
    assert fit(tmp_path, 0, resume=True) == full

    # Full-batch SGD has no momentum, RNG or cursor state between steps.
    split = tmp_path / "split"
    split.mkdir()
    partial, _, checkpoint = fit(split, 16)
    assert loss < partial[0] < initial[0]
    assert checkpoint.keys() == saved.keys() and checkpoint != saved
    assert fit(split, 16, resume=True) == full


def test_evidence_bound_path(tmp_path):
    ir = compile_model("graph")
    inputs = graph_input()
    summary = execute(ir, tmp_path, "Summarize", inputs)[0]["fields"]
    assert summary["status"] == "VERIFIED"
    assert summary["proof_path"] == ["ab", "bc"]
    proof = {k: inputs[k] for k in ("units", "trusted", "start", "goal", "depth")}
    proof["path"] = summary["proof_path"]
    assert execute(ir, tmp_path, "VerifyProof", proof)[0] is True
    inputs["trusted"][1]["revision"] = 2
    assert execute(ir, tmp_path, "VerifyProof", proof)[0] is False
    assert execute(ir, tmp_path, "Summarize", inputs)[0]["fields"]["status"] != "VERIFIED"


def test_semantic_evidence(tmp_path):
    ir = compile_model("semantic")

    def decide(*facts):
        inputs = dict(subject="sample", revision=1, facts=list(facts))
        return execute(ir, tmp_path, "Decide", inputs)[0]["fields"]

    yes = observation()
    no = dict(observation(False), id="counter")
    assert decide()["status"] == "UNKNOWN"
    assert decide(dict(yes, id=""), dict(yes, revision=2),
                  dict(yes, subject="other"))["status"] == "UNKNOWN"
    assert decide(yes) == dict(status="VERIFIED", support=["record"], opposition=[])
    assert decide(no, yes) == decide(yes, no) == dict(
        status="CONTRADICTED", support=["record"], opposition=["counter"])


def test_predictions_are_proposals(tmp_path):
    ir = compile_model("mlp")
    execute(ir, tmp_path, "Fit", dict(steps=32, resume=False))

    def assess(a, b, *facts):
        inputs = dict(a=a, b=b, subject="sample", revision=1, facts=list(facts))
        return execute(ir, tmp_path, "Assess", inputs)[0]["fields"]

    high = assess(9.0, 0.2)
    assert high["probability_zero"] > 0.9 and high["proposal"] == "class_zero"
    assert high["decision"]["fields"]["status"] == "UNKNOWN"
    yes = observation()
    no = dict(observation(False), id="counter")
    supported = assess(9.0, 0.2, yes)
    assert supported["probability_zero"] == high["probability_zero"]
    assert supported["decision"]["fields"]["status"] == "VERIFIED"
    assert assess(9.0, 0.2, yes, no)["decision"]["fields"]["status"] == "CONTRADICTED"
    opposite = assess(0.2, 9.0, yes)
    assert opposite["probability_zero"] < 0.1 and opposite["proposal"] == "class_one"
    assert opposite["decision"]["fields"]["opposition"] == ["record"]
    assert opposite["decision"]["fields"]["status"] == "CONTRADICTED"
    tied = assess(0.0, 0.0, no)
    assert tied["probability_zero"] == 0.5
    assert tied["proposal"] == "UNKNOWN"
    assert tied["decision"]["fields"]["status"] == "UNKNOWN"


def test_train_and_query_project(tmp_path):
    (tmp_path / "main.rsn").write_bytes(SOURCES["mlp"].read_bytes())
    (tmp_path / "reason.toml").write_text(
        '[package]\nname = "classification"\nversion = "0.1.0"\n[source]\nentry = "main.rsn"\n')

    def run(entry, inputs, permission):
        (tmp_path / "input.json").write_text(json.dumps(inputs))
        proc = subprocess.run(
            [sys.executable, HERE.parent / "reason", "run", "--entry", entry,
             "--inputs", "input.json", permission, "--json"],
            cwd=tmp_path, text=True, capture_output=True, timeout=30)
        assert proc.returncode == 0, proc.stdout + proc.stderr
        return json.loads(proc.stdout)["runtime_result"]["result"]

    assert run("Fit", dict(steps=32, resume=False), "--allow-write")[1] >= 0.70
    query = dict(a=9.0, b=0.2, subject="sample", revision=1, facts=[])
    result = run("Assess", query, "--allow-read")["fields"]
    assert result["probability_zero"] > 0.9
    assert result["decision"]["fields"]["status"] == "UNKNOWN"
