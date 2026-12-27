"""Compare resident CNN loops to a saved Phase 16 host, including optimizer state."""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

from gpu_batch import ROOT, compare, tensor
from gpu_resume import program


def train(dynamic, end=40, resume=False):
    if not dynamic:
        return program(end, resume)
    text = Path(__file__).with_name("gpu_dynamic.rsn").read_text()
    if resume:
        restore = program(end, True)
        text = (text[:text.index("    let a =")] +
                restore[restore.index("    let saved ="):restore.index("    while step")] +
                text[text.index("    while step"):])
    return text.replace("step <= 40", f"step <= {end}")


def measure(folder, args, dynamic, mixed):
    source = folder / "graph.rsn"
    packet = folder / "cnn.rstensor"
    cli = [ROOT / "reason", "run", source, "--allow-read", "--allow-write", "--device"]

    def config(mode):
        host = args.baseline if mode.startswith("phase16") else args.host
        return dict(os.environ, REASONSCRIPT_RUNTIME_HOST=str(host.resolve()),
                    REASONSCRIPT_GPU_MIXED=str(int(mixed)), REASONSCRIPT_GPU_TIMING="0",
                    REASONSCRIPT_GPU_ACTIVATIONS_F16="0", REASONSCRIPT_GPU_COMPILE="1",
                    REASONSCRIPT_GPU_SCHEDULE_CACHE=str(int(mode != "uncached")),
                    REASONSCRIPT_GPU_FUSE_DW=str(int(mode.endswith("fused"))),
                    REASONSCRIPT_NUMERIC_MODE="native-fast")

    def once(text, mode, device="gpu"):
        source.write_text(text)
        proc = subprocess.run(cli + [device, "--runtime-only", "--json"], env=config(mode),
                              text=True, capture_output=True)
        doc = json.loads(proc.stdout)
        assert doc["ok"], doc["diagnostics"]
        return doc["runtime_result"]

    def report(**fields):
        print(json.dumps(dict(dynamic=dynamic, mixed=mixed, **fields)), flush=True)

    def weights(state):
        return ([1152], state[1][12:588] + state[1][1748:2324])

    text = train(dynamic)
    cpu = once(text, "phase17", "cpu")
    reference = weights(tensor(packet))
    modes = ["phase16", "phase17", "uncached", "fused"]
    if not dynamic:
        modes.append("phase16-fused")
    with ExitStack() as stack:
        workers = {m: stack.enter_context(subprocess.Popen(
            cli + ["gpu", "--resident"], env=config(m), stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, text=True)) for m in modes}
        try:
            for j in range(args.rounds + 1):
                for m in modes[j % len(modes):] + modes[:j % len(modes)]:
                    worker = workers[m]
                    start = time.perf_counter()
                    print("run", file=worker.stdin, flush=True)
                    response = json.loads(worker.stdout.readline())
                    ms = (time.perf_counter() - start) * 1000
                    assert response["ok"], response
                    r = response["runtime_result"]
                    g = r["runtime_metrics"]["gpu"]
                    state = tensor(packet)
                    if m == "phase16" and j == 0:
                        baseline = state
                    error = compare(baseline, state)
                    if not m.startswith("phase16"):
                        assert g["compiled_steps"] == 40 and g["compiled_runs"] == 1
                        assert g["compiled_cache_hits"] == int(j > 0 and m != "uncached")
                        assert g["conv_adamw_fusions"] == (80 if m == "fused" else 0)
                        assert error["bit_equal"], error
                    report(mode=m, ms=ms, warmup=j == 0, gpu=g, phase16=error,
                           result=r["result"], cpu_loss=cpu["result"],
                           cpu_weights=compare(reference, weights(state)))
        finally:
            for p in workers.values():
                if p.poll() is None:
                    print("quit", file=p.stdin, flush=True)
    if dynamic:
        for m in ("phase17", "fused"):
            once(train(True, 17), m)
            resumed = once(train(True, 40, True), m)
            assert resumed["runtime_metrics"]["gpu"]["compiled_steps"] == 23
            assert compare(baseline, tensor(packet))["bit_equal"]
            report(mode=m, split_equal=True)
        fixed_stream = text.replace("10,157,step", "10,157,1")
        assert once(fixed_stream, "phase17")["runtime_metrics"]["gpu"]["compiled_steps"] == 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT/"ReasonRuntime/target/release/reason-runtime-host")
    parser.add_argument("--rounds", type=int, default=12)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as folder:
        for dynamic in (True, False):
            for mixed in (False, True):
                measure(Path(folder), args, dynamic, mixed)
