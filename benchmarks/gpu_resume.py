"""Check a split AdamW run and compare GPU graphs to the saved Phase 13 host."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

from gpu_batch import ROOT, compare, tensor


def program(steps, resume=False, checkpoint=True):
    text = Path(__file__).with_name("gpu_multilayer.rsn").read_text()
    text = text.replace("step <= 40", f"step <= {steps}")
    if resume:
        text = text[:text.index("    let a =")] + '''    let saved = optimizer.adamw_restore(tensor.load("cnn.rstensor"))
    let a = tensor.parameter(saved[1])
    let ma = saved[2]
    let va = saved[3]
    let b = tensor.parameter(saved[4])
    let mb = saved[5]
    let vb = saved[6]
    let step = tensor.scalar(saved[0]) + 1
''' + text[text.index("    while step"):]
    if not checkpoint:
        text = text[:text.index("    let state")] + ''.join(
            f'    tensor.save({k},"{k}.rstensor",true)\n' for k in ("a", "b", "ma", "mb", "va", "vb")
        ) + text[text.index("    let hidden"):]
    return text


def measure(args, folder, mixed):
    path = folder / "train.rsn"
    cache = folder / "cache"
    env = dict(os.environ, REASONSCRIPT_GPU_MIXED=str(int(mixed)),
               REASONSCRIPT_NUMERIC_MODE="native-fast", REASONSCRIPT_RUNTIME_HOST=str(args.host.resolve()))
    env.pop("REASONSCRIPT_IR_CACHE_DIR", None)
    cmd = [ROOT / "reason", "run", path, "--allow-write", "--allow-read", "--device"]

    def run(mode, source, cached=False):
        path.write_text(source)
        config = dict(env)
        if mode == "phase13":
            config["REASONSCRIPT_RUNTIME_HOST"] = str(args.baseline.resolve())
        if cached:
            config["REASONSCRIPT_IR_CACHE_DIR"] = str(cache)
        start = time.perf_counter()
        proc = subprocess.run(cmd + ["cpu" if mode == "cpu" else "gpu", "--runtime-only", "--json"],
                              capture_output=True, env=config)
        ms = (time.perf_counter()-start)*1000
        doc = json.loads(proc.stdout)
        if not doc["ok"]:
            raise RuntimeError(doc["diagnostics"])
        return ms, doc["runtime_result"], doc.get("ir_cache")

    packet = folder / "cnn.rstensor"
    _, full, _ = run("phase14", program(40))
    original = packet.read_bytes()
    run("phase14", program(17))
    _, resumed, _ = run("phase14", program(40, resume=True))
    assert original == packet.read_bytes() and resumed["result"] == full["result"]
    print(json.dumps(dict(mixed=mixed, resume=True, bit_equal=True, loss=full["result"],
                          metrics=resumed["runtime_metrics"]["gpu"])), flush=True)
    source = program(40, checkpoint=False)
    _, cpu, _ = run("cpu", source)
    def read():
        return {k: tensor(folder/f"{k}.rstensor") for k in ("a", "b", "ma", "mb", "va", "vb")}
    reference = read()
    for i in range(args.rounds):
        for mode in ["phase13", "phase14", "cached"][::1 if i%2 == 0 else -1]:
            ms, result, hit = run(mode, source, mode == "cached")
            m = result["runtime_metrics"]["gpu"]
            data = read()
            if mode == "phase13":
                baseline = data
            else:
                assert m["joined_training_graphs"] == 40 and m["optimizer_steps"] == 80
            if mode == "cached" and i:
                assert hit == "disk"
            print(json.dumps(dict(mode=mode, mixed=mixed, ms=ms, cache=hit, loss=result["result"],
                                  cpu_loss=cpu["result"], metrics=m,
                                  cpu={k: compare(reference[k], data[k]) for k in data},
                                  phase13={k: compare(baseline[k], data[k]) for k in data})), flush=True)
            assert abs(cpu["result"]-result["result"]) < 0.0001
    with subprocess.Popen(cmd + ["gpu", "--resident"], env=env, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, text=True) as worker:
        for i in range(args.rounds):
            start = time.perf_counter()
            print("run", file=worker.stdin, flush=True)
            response = json.loads(worker.stdout.readline())
            ms = (time.perf_counter()-start)*1000
            result = response["runtime_result"]
            m = result["runtime_metrics"]["gpu"]
            assert result["result"] == full["result"] and m["resident_reuse"] == bool(i)
            assert all(compare(value,readback)["bit_equal"] for value,readback in zip(data.values(),read().values()))
            print(json.dumps(dict(mode="resident", mixed=mixed, ms=ms, cache=response["ir_cache"],
                                  loss=result["result"], metrics=m)), flush=True)
        print("quit", file=worker.stdin, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT / "ReasonRuntime/target/release/reason-runtime-host")
    parser.add_argument("--rounds", type=int, default=6)
    args = parser.parse_args()
    for mixed in (True, False):
        with tempfile.TemporaryDirectory() as directory:
            measure(args, Path(directory), mixed)
