"""Exercise the relocated executable, without the development toolchain on PATH."""
import json
import os
from pathlib import Path
import shutil
import subprocess

import jsonschema
import pytest

from benchmarks.model_bundle import requests
from benchmarks.model_suite import SOURCES, TRAINABLE
from scripts.package_native import EXE, ROOT, package, verify


@pytest.fixture(scope="module")
def native(tmp_path_factory):
    scratch = tmp_path_factory.mktemp("native")
    archive = os.environ.get("REASONSCRIPT_NATIVE_ARCHIVE") or package(scratch)
    shutil.unpack_archive(archive, scratch)
    folder = (scratch / "reasonscript-native").rename(scratch / "移動 test")
    verify(folder)
    return folder / "bin" / EXE


def call(binary, cwd, *args, status=0):
    env = {k: os.environ[k] for k in ("SystemRoot", "TMP", "TEMP") if k in os.environ}
    p = subprocess.run([binary, *args], env=dict(env, PATH=""), cwd=cwd,
                       capture_output=True, timeout=40)
    assert p.returncode == status and not p.stderr, (p.returncode, p.stdout[:500], p.stderr)
    return json.loads(p.stdout) if p.stdout else None


def test_package(native, tmp_path):
    root = native.parents[1]
    manifest = json.loads((root / "manifest.json").read_text())
    assert manifest["files"] == sorted(p.relative_to(root).as_posix()
                                       for p in root.rglob("*") if p.is_file())
    clone = shutil.copytree(root, tmp_path / "bad")
    (clone / "VERSION").write_text("corrupt")
    with pytest.raises(ValueError, match="checksum"):
        verify(clone)
    single = shutil.copy2(native, tmp_path / EXE)
    assert set(call(single, tmp_path, "doctor")["self_tests"].values()) == {"PASS"}
    caps = call(single, tmp_path, "capabilities")
    assert caps["backend"] == "cpu" and not caps["gpu"] and not caps["vision"]
    assert caps["versions"] == call(single, tmp_path, "version")
    assert manifest["runtime_abi"] == caps["versions"]["runtime_abi"]
    assert len(caps["commands"]) == 9
    for command in caps["commands"]:
        assert command in call(single, tmp_path, command, "--help", "--json")["help"]


def test_envelopes(native, tmp_path):
    source = tmp_path / "計算 test.rsn"
    source.write_text("module Sample {\n calculation Answer {\n  result = 40 + 2\n }\n}\n")
    assert call(native, tmp_path, "check", source)["ok"]
    ir = call(native, tmp_path, "compile", source)
    direct = call(native, tmp_path, "run", source)
    assert direct["calculation_results"] == {"Answer": 42}
    assert list(tmp_path.iterdir()) == [source]
    assert call(native, tmp_path, "request", source, "--out", "saved.json") is None
    req = json.loads((tmp_path / "saved.json").read_text())
    jsonschema.validate(req, json.loads((ROOT / "schemas/runtime_request.schema.json").read_text()))
    assert ir == req["program"]
    assert call(native, tmp_path, "execute", "saved.json")["calculation_results"] == {"Answer": 42}
    assert call(native, tmp_path, "run", "missing", status=4)["diagnostics"]
    for expr in ("1 +", "1 + true", "graph.unsupported()"):
        source.write_text(f"module Sample {{\n calculation Answer {{\n  result = {expr}\n }}\n}}\n")
        diagnostic = call(native, tmp_path, "check", source, "--json", status=2)["diagnostics"][0]
        assert diagnostic["line"] == 3 and diagnostic["column"] > 0


def test_policy(native, tmp_path):
    root = tmp_path / "保存 先"
    root.mkdir()
    args = [SOURCES["linear"], "--entry", "Fit", "--inputs", "data.json"]
    data = tmp_path / "data.json"
    for bad in ("{", "{}", "[]"):
        data.write_text(bad)
        assert call(native, tmp_path, "run", *args, status=2)["diagnostics"]
    data.write_text('{"steps":"bad","resume":false}')
    assert call(native, tmp_path, "run", *args, status=3)["diagnostics"]
    data.write_text('{"steps":1,"resume":false}')
    for entry in ("Predict", "Missing"):
        call(native, tmp_path, "run", SOURCES["mlp"], "--entry", entry, status=2)
    for flags in ([], ["--allow-read"]):
        call(native, tmp_path, "run", *args, *flags, status=3)
    req = call(native, tmp_path, "request", *args, "--allow-write")
    req["context"]["resource_root"] = str(tmp_path)
    req["context"]["limits"]["max_vm_instructions"] = 1000000
    (tmp_path / "req").write_text(json.dumps(req))
    call(native, tmp_path, "execute", "req", status=2)
    replay = ["execute", "req", "--resource-root", root, "--allow-write"]
    (tmp_path / "limit").write_text('{"max_vm_instructions":1}')
    call(native, tmp_path, *replay, "--limits", "limit", status=3)
    assert not list(root.iterdir())
    assert call(native, tmp_path, *replay)["ok"]
    assert (root / "linear.rstensor").exists() and not list(tmp_path.glob("*.rstensor"))
    data.write_text('{"steps":0,"resume":true}')
    call(native, tmp_path, "run", *args, "--resource-root", root, "--allow-write", status=3)


def test_paths(native, tmp_path):
    root = tmp_path / "work"
    root.mkdir()
    source = tmp_path / "save.rsn"
    def reject(path):
        source.write_text(SOURCES["linear"].read_text().replace("linear.rstensor", path))
        inputs = native.parents[1] / "inputs/train.json"
        result = call(native, tmp_path, "run", source, "--entry", "Fit", "--inputs", inputs,
                      "--allow-write", "--resource-root", root, status=3)
        assert result["diagnostics"][0]["code"] == "TIO-002"
        assert not (tmp_path / "escape.rstensor").exists()
    reject("../escape.rstensor")
    try:
        (root / "link").symlink_to(tmp_path, target_is_directory=True)
    except OSError as exc:
        if os.name == "nt" and exc.winerror == 1314:
            subprocess.run(["cmd", "/c", "mklink", "/J", root / "link", tmp_path], check=True)
        else:
            raise
    reject("link/escape.rstensor")


def test_all_models(native, compiler, native_runtime_host, tmp_path):
    # Run the same source, inputs and permissions via the two original commands.
    old, new = tmp_path / "old", tmp_path / "new"
    old.mkdir()
    new.mkdir()
    for label, case in requests():
        model = case["request_id"].split("-")[0]
        source = native.parents[1] / "examples" / f"{model}.rsn"
        inputs = tmp_path / "inputs.json"
        inputs.write_text(json.dumps(case["inputs"]))
        flags = ["--allow-" + key for key in ("read", "write")
                 if case["context"]["capabilities"]["filesystem_" + key]]
        args = [source, "--entry", case["entry"], "--inputs", inputs, *flags]
        request = call(compiler, old, "request", *args)
        (old / "req").write_text(json.dumps(request))
        expected = call(native_runtime_host, old, "req")
        actual = call(native, new, "run", *args)
        assert actual["calculation_results"] == expected["calculation_results"], label
        for f in old.glob("*.rstensor"):
            assert f.read_bytes() == (new / f.name).read_bytes(), label
        if model in TRAINABLE and label.endswith("-half"):
            # Exchange the two independently produced checkpoints.
            for f in old.glob("*.rstensor"):
                if f.name != "prediction.rstensor":
                    other = new / f.name
                    a, b = f.read_bytes(), other.read_bytes()
                    f.write_bytes(b)
                    other.write_bytes(a)
        if label.endswith("-train"):
            continuous = {f.name: f.read_bytes() for f in new.glob("*.rstensor")}
        if label.endswith("-resume"):
            assert continuous == {f.name: f.read_bytes() for f in new.glob("*.rstensor")}


@pytest.fixture
def classify(native, tmp_path):
    root = native.parents[1]
    for name in ("xor", "rings"):
        shutil.copyfile(root / f"inputs/{name}.csv", tmp_path / f"{name}.csv")

    def run(entry, inputs, model="weights", status=0, limits=None, read=True, source=None):
        (tmp_path / "args.json").write_text(json.dumps(inputs))
        flags = ["--allow-read"] if read else []
        if entry in ("Prepare", "Fit"):
            flags.append("--allow-write")
        if limits:
            (tmp_path / "budget.json").write_text(json.dumps(limits))
            flags.extend(["--limits", "budget.json"])
        result = call(native, tmp_path, "run", source or root / "examples/classifier.rsn",
                      "--entry", entry, "--inputs", "args.json", "--model-dir", model,
                      *flags, status=status)
        if status:
            assert result["diagnostics"]
        else:
            return result["result"]
    return run


def generation(folder):
    pointer = json.loads((folder / "current.json").read_bytes())
    return {p.name: p.read_bytes() for p in (folder / pointer["generation"]).iterdir()}


def test_classifier_prepare(classify, tmp_path):
    from benchmarks.classifier.data import config
    cfg = dict(config("xor"), dataset="a.csv", split=[60, 20, 20])
    csv = tmp_path / "a.csv"
    csv.write_text("".join(f"{i},7,{i % 2}\n" for i in range(51)))
    a = classify("Prepare", cfg)
    assert [a[k] for k in ("train", "validation", "test")] == [30, 10, 11]
    assert sorted(a["ids"]) == list(range(51))
    assert a["mean"] == pytest.approx([sum(a["ids"][:30]) / 30, 7])
    assert a["scale"][1] == 1
    assert classify("Prepare", dict(cfg, seed=29))["ids"] != a["ids"]
    shutil.copyfile(tmp_path / "weights/dataset.rstensor", tmp_path / "a.rstensor")
    data = dict(features=[[i, 7] for i in range(51)], labels=[i % 2 for i in range(51)])
    other = tmp_path / "a.json"
    other.write_text(json.dumps(data))
    for name in ("a.rstensor", "a.json"):
        assert classify("Prepare", dict(cfg, dataset=name)) == a
    data["features"][a["ids"][-1]][0] = 9999
    other.write_text(json.dumps(data))
    assert classify("Prepare", dict(cfg, dataset="a.json"))["mean"] == a["mean"]
    data["labels"].pop()
    other.write_text(json.dumps(data))
    classify("Prepare", dict(cfg, dataset="a.json"), status=2)
    classify("Prepare", cfg, read=False, status=2)
    classify("Prepare", cfg, limits={"max_elements": 20}, status=2)
    for change in [dict(split=[60, 0, 40]), dict(split=[60, 20, 10]), dict(seed=-1),
                   dict(epochs=0), dict(batch_size=0), dict(learning_rate=-1),
                   dict(dataset="../a.csv"), dict(classes=1)]:
        classify("Fit", dict(cfg, **change), status=2)
    for row in ("", "3,1", "1,,1", "1,NaN,0", "inf,3,1", "1,3,2", "1,3,0.5"):
        csv.write_text("1,2,0\n" * 20 + row + "\n" if row else "")
        classify("Prepare", cfg, status=2)


@pytest.mark.parametrize("batch", [1, 16, 32, 64, 128, 161])
def test_classifier_resume(classify, tmp_path, batch):
    from benchmarks.classifier.data import config
    data = tmp_path / "xor.csv"
    data.write_bytes(b"".join(data.read_bytes().splitlines(keepends=True)[:202]))
    cfg = dict(config("xor"), epochs=2, batch_size=batch)
    complete = classify("Fit", cfg, "whole")
    assert complete["updates"] == 2 * ((161 + batch - 1) // batch)
    partial = classify("Fit", dict(cfg, max_steps=1))
    assert partial["offset"] == batch % 161
    before = generation(tmp_path / "weights")
    resume = dict(cfg, resume=True)
    classify("Fit", dict(resume, learning_rate=0.01), status=2)
    classify("Fit", resume, limits={"max_vm_instructions": 1}, status=3)
    assert before == generation(tmp_path / "weights")
    assert classify("Fit", resume)["loss"][1] == complete["loss"][1]
    after = generation(tmp_path / "weights")
    assert after == generation(tmp_path / "whole")
    assert len(after) == 5 and all(before[k] != after[k] for k in after)


def test_classifier_integrity(classify, native, tmp_path):
    from benchmarks.classifier.data import config
    predict = dict(rows=[[1, 2]])
    classify("Predict", predict, status=4)
    cfg = dict(config("xor"), max_steps=1)
    classify("Fit", cfg)
    classify("Predict", dict(rows=[[1]]), status=2)
    classify("Predict", dict(rows=[]), status=2)
    src = tmp_path / "edited.rsn"
    src.write_bytes((native.parents[1] / "examples/classifier.rsn").read_bytes() + b"\n")
    classify("Predict", predict, source=src, status=2)
    with (tmp_path / "xor.csv").open("a") as out:
        out.write("1,1,0\n")
    classify("Fit", dict(cfg, resume=True), status=2)
    w = next((tmp_path / "weights").glob("*/w.rstensor"))
    w.write_bytes(b"bad")
    classify("Predict", predict, status=2)
    w.unlink()
    classify("Predict", predict, status=4)


def check_reference(files, samples, result, prediction):
    """Independent scalar f64 forward pass and per-class counts on original row IDs."""
    import math
    import struct

    state = json.loads(files["state.json"])

    def weights(name):
        raw = files[name + ".rstensor"]
        offset = 12 + int.from_bytes(raw[8:12], "little")
        return struct.unpack("<" + "d" * ((len(raw) - offset) // 8), raw[offset:])

    w, b, v, c = map(weights, "wbvc")
    n = len(c)
    matrix = [[0] * n for _ in c]
    loss = 0
    for index, row_id in enumerate(result["ids"]):
        *row, label = samples[row_id]
        x = [(a - m) / s for a, m, s in zip(row, state["mean"], state["scale"])]
        h = [max(0, bias + sum(a * k for a, k in zip(x, w[i::len(b)]))) for i, bias in enumerate(b)]
        z = [bias + sum(a * k for a, k in zip(h, v[i::n])) for i, bias in enumerate(c)]
        exp = [math.exp(a - max(z)) for a in z]
        p = [a / sum(exp) for a in exp]
        if index < len(prediction["probabilities"]):
            assert p == pytest.approx(prediction["probabilities"][index], abs=1e-9)
        guess = p.index(max(p))
        assert guess == result["predictions"][index]
        matrix[int(label)][guess] += 1
        loss -= math.log(p[int(label)] + 1e-12)
    count = len(result["ids"])
    assert result["confusion"] == matrix
    assert result["loss"] == pytest.approx(loss / count, abs=1e-7)
    assert result["accuracy"] == pytest.approx(sum(matrix[i][i] for i in range(n)) / count, abs=1e-9)
    scores = []
    for i, row in enumerate(matrix):
        p = row[i] / max(1, sum(r[i] for r in matrix))
        r = row[i] / max(1, sum(row))
        scores.append(2 * p * r / (p + r) if p + r else 0)
        assert result["precision"][i] == pytest.approx(p, abs=1e-9)
        assert result["recall"][i] == pytest.approx(r, abs=1e-9)
    assert result["f1"] == pytest.approx(scores, abs=1e-9)
    assert result["macro_f1"] == pytest.approx(sum(scores) / n, abs=1e-9)


@pytest.mark.parametrize("name", ["xor", "rings"])
@pytest.mark.parametrize("seed", [11, 29, 47])
def test_classifier_generalization(classify, tmp_path, name, seed):
    from benchmarks.classifier.data import CASES, config
    cfg = config(name, seed)
    samples = [list(map(float, row.split(","))) for row in (tmp_path / cfg["dataset"]).read_text().splitlines()]
    assert len(samples) == CASES[name]["rows"]
    split = classify("Prepare", cfg)
    for control in (False, True):
        model = "control" if control else "weights"
        fit = classify("Fit", dict(cfg, shuffle_labels=control), model,
                       limits=dict(max_live_tensors=48, max_autograd_nodes=32))
        assert fit["updates"] >= 1000
        weights = generation(tmp_path / model)
        report = classify("Evaluate", dict(dataset=cfg["dataset"], partition="test"), model)
        assert report["ids"] == split["ids"][-split["test"]:]
        rows = [samples[i][:-1] for i in report["ids"][:80]]
        prediction = classify("Predict", dict(rows=rows), model)
        assert prediction["predictions"] == report["predictions"][:80]
        check_reference(weights, samples, report, prediction)
        assert generation(tmp_path / model) == weights
        print(name, seed, control, fit["loss"], report["accuracy"], report["macro_f1"])
        if control:
            assert baseline - report["accuracy"] >= 0.20
        else:
            baseline = report["accuracy"]
            assert fit["loss"][1] < fit["loss"][0]
            assert baseline >= CASES[name]["minimum"] and report["macro_f1"] >= 0.90
    if name == "rings":
        sample = dict(rows=[[1.4, 0.0]], subject="sample", revision=1)
        fact = dict(subject="sample", revision=1, label=1, positive=True, id="observation")
        for facts, status in [([], "UNKNOWN"), ([dict(fact, revision=2)], "UNKNOWN"),
                              ([dict(fact, label=0)], "UNKNOWN"), ([fact], "VERIFIED"),
                              ([fact, dict(fact, positive=False)], "CONTRADICTED")]:
            assert classify("Assess", dict(sample, facts=facts))["status"] == status


@pytest.mark.parametrize("name", "klmn")
def test_digits_holdout(native, tmp_path, name):
    import hashlib
    from benchmarks.digit_suite import run
    folder = native.parents[1] / "digits"
    for line in (folder / "NOTICE.txt").read_text().splitlines()[-2:]:
        digest, filename = line.split()
        assert hashlib.sha256((folder / filename).read_bytes()).hexdigest() == digest
    run(native, folder, tmp_path, name, 11, False)


@pytest.mark.parametrize("method", ["sgd", "momentum", "adam", "adamw"])
def test_digits_replay(native, tmp_path, classify, method):
    folder = native.parents[1] / "digits"
    source = folder / "m.rsn"
    (tmp_path / "train.csv").write_bytes(b"".join((folder / "train.csv").read_bytes().splitlines(True)[:151]))
    cfg = json.loads((folder / "fit.json").read_bytes())
    cfg.update(epochs=4)
    cfg["config"].update(batch=32)
    cfg["config"]["optimizer"].update(method=method, every_steps=4, every_epochs=2)
    if method == "adamw":
        cfg["config"]["optimizer"]["decay"] = 0.05
    ref = classify("Fit", cfg, "whole", source=source)
    partial = classify("Fit", dict(cfg, max_steps=7), source=source)
    assert partial["offset"] == 64 and partial["epoch"] == 1
    assert classify("Fit", dict(cfg, resume=True), source=source) == ref
    assert generation(tmp_path / "weights") == generation(tmp_path / "whole")
    assert ref["rate"] == pytest.approx(0.003 * 0.5**5)
    before = generation(tmp_path / "weights")
    classify("Fit", cfg, source=source, limits={"max_autograd_nodes": 1}, status=3)
    classify("Fit", cfg, source=source, limits={"max_tensor_bytes": 128}, status=2)
    classify("Fit", cfg, source=source, limits={"max_managed_bytes": 120000}, status=3)
    assert generation(tmp_path / "weights") == before
    args = json.loads((folder / "predict.json").read_bytes())
    classify("Predict", args, source=folder / "n.rsn", status=2)
    ptr = json.loads((tmp_path / "weights/current.json").read_bytes())
    param = tmp_path / "weights" / ptr["generation"] / "first_layer1_weight.rstensor"
    param.write_bytes(b"broken")
    classify("Predict", args, source=source, status=2)
    param.unlink()
    classify("Predict", args, source=source, status=4)


def test_digits_user_model(native, classify, tmp_path):
    folder = native.parents[1] / "digits"
    cfg = json.loads((folder / "fit.json").read_bytes())
    cfg.update(dataset="xor.csv", epochs=12)
    cfg["config"].update(patience=2, min_delta=100)
    source = tmp_path / "custom.rsn"
    custom = (folder / "l.rsn").read_text().replace("inputs: 64", "inputs: 2").replace(
        "128", "7").replace("outputs: 10", "outputs: 2").replace('"relu"', '"tanh"')
    source.write_text(custom)
    report = classify("Fit", cfg, source=source)
    assert report["stopped"] and report["epoch"] == 3
    classify("Evaluate", dict(dataset="xor.csv", partition="test"), source=source, status=2)
    classify("Fit", dict(cfg, config=dict(cfg["config"], optimizer={})), source=source, status=2)
    for invalid in [custom.replace("layer2", "layer1"), custom.replace("inputs: 7", "inputs: 8"),
                    custom.replace("0.2", "1.0"), custom.replace('"tanh"', '"missing"')]:
        source.write_text(invalid)
        classify("Fit", cfg, source=source, status=2)


def test_digits_evidence(native, tmp_path):
    src = native.parents[1] / "digits/k.rsn"
    fact = dict(subject="s", revision=1, id="proof", label=0, positive=True)
    args = dict(proposal=0, confidence=0.9, margin=0.8, entropy=0.5, subject="s", revision=1, facts=[fact])
    for overrides, expected in [({}, "VERIFIED"), (dict(confidence=0.5), "UNKNOWN"),
                                (dict(margin=0.1), "UNKNOWN"), (dict(entropy=2.0), "UNKNOWN"),
                                (dict(facts=[]), "UNKNOWN"), (dict(revision=2), "UNKNOWN"),
                                (dict(facts=[fact, dict(fact, positive=False)]), "CONTRADICTED")]:
        (tmp_path / "query").write_text(json.dumps(dict(args, **overrides)))
        report = call(native, tmp_path, "run", src, "--entry", "Assess", "--inputs", "query")
        assert report["calculation_results"]["fn.Classifier::Assess"] == expected
