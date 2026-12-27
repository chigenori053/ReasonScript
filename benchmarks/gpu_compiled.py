"""Measure whole-loop compilation against a saved Phase 15 host on Metal."""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

from gpu_batch import ROOT, tensor, compare
from gpu_resume import program


def main(folder, args):
    source = folder / "graph.rsn"
    packet = folder / "cnn.rstensor"
    cli = [ROOT / "reason", "run", source, "--allow-read", "--allow-write", "--device"]

    def config(mode, mixed, timing=False, packed=False):
        host = args.baseline if mode == "phase15" else args.host
        return dict(os.environ, REASONSCRIPT_RUNTIME_HOST=str(host.resolve()),
                    REASONSCRIPT_GPU_MIXED=str(int(mixed)), REASONSCRIPT_GPU_TIMING=str(int(timing)),
                    REASONSCRIPT_GPU_ACTIVATIONS_F16=str(int(packed)),
                    REASONSCRIPT_GPU_COMPILE=str(int(mode != "vm")),
                    REASONSCRIPT_GPU_FUSE_DW=str(int(mode == "fused")),
                    REASONSCRIPT_NUMERIC_MODE="native-fast")

    def once(text, env, device="gpu"):
        source.write_text(text)
        proc = subprocess.run(cli + [device, "--runtime-only", "--json"], env=env, text=True, capture_output=True)
        doc = json.loads(proc.stdout)
        assert doc["ok"], doc["diagnostics"]
        return doc["runtime_result"]

    def report(mode, mixed, steps, r, **extra):
        metrics = r["runtime_metrics"]
        print(json.dumps(dict(mode=mode, mixed=mixed, steps=steps, result=r["result"],
                              instructions=metrics["vm_instruction_count"], gpu=metrics["gpu"], **extra)),
              flush=True)

    def weights(packet):
        # Six header words, then shape and three dtype-prefixed tensors per layer.
        return ([1152], packet[1][12:588] + packet[1][1748:2324])

    cpu = once(program(40), config("compiled", False), "cpu")
    reference = tensor(packet)
    for mixed, steps in [(False, 40), (True, 40), (True, 12)]:
        packed = steps == 12
        text = program(steps)
        modes = ["phase15", "compiled"]
        if packed:
            text = text.replace("2, 8,", "2, 32,").replace("8,8,3,3", "32,32,3,3")
        else:
            modes += ["fused", "vm"]
        source.write_text(text)
        with ExitStack() as stack:
            workers = {mode: stack.enter_context(subprocess.Popen(
                cli + ["gpu", "--resident"], env=config(mode, mixed, packed=packed),
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)) for mode in modes}
            for j in range(args.rounds+1):
                for mode in modes[j % len(modes):] + modes[:j % len(modes)]:
                    p = workers[mode]
                    start = time.perf_counter()
                    print("run", file=p.stdin, flush=True)
                    response = json.loads(p.stdout.readline())
                    elapsed = (time.perf_counter()-start)*1000
                    assert response["ok"], response
                    r = response["runtime_result"]
                    g = r["runtime_metrics"]["gpu"]
                    if mode == "phase15" and j == 0:
                        baseline = tensor(packet)
                    state = tensor(packet)
                    error = compare(baseline, state)
                    assert g["optimizer_steps"] == 2 * steps
                    assert g.get("compiled_steps", 0) == (steps if mode in ("compiled", "fused") else 0)
                    if mode == "fused":
                        assert g["conv_adamw_fusions"] == steps*2 and error["max_abs"] < 1e-5
                    else:
                        assert error["bit_equal"], error
                    report(mode, mixed, steps, r, warmup=j == 0, ms=elapsed, phase15=error,
                           cpu_loss=cpu["result"] if not packed else None,
                           cpu_weights=compare(weights(reference), weights(state)) if not packed else None)
            for p in workers.values():
                print("quit", file=p.stdin, flush=True)

        for mode in modes:
            profile = once(text, config(mode, mixed, True, packed))
            report(mode, mixed, steps, profile, timing=True)
        if not packed:
            for mode in ("compiled", "fused"):
                env = config(mode, mixed)
                once(text, env)
                original = packet.read_bytes()
                once(program(17), env)
                resumed = once(program(40, resume=True), env)
                assert original == packet.read_bytes()
                report(mode, mixed, steps, resumed, split_equal=True)

    # An observable intermediate or an input that changes every step must
    # keep the original VM semantics.
    for text in (program(5).replace("let step = 1", "let error = y\n    let step = 1").replace("let error = tensor", "error = tensor").replace("tensor.multiply(residual,residual)", "tensor.multiply(error,error)"),
                 program(5).replace("let z = tensor.conv2d(x,", 'let batch = tensor.random_normal([2,8,16,16],0.0,0.1,42,step,"f32")\n      let z = tensor.conv2d(batch,')):
        r = once(text, config("compiled", False))
        assert r["runtime_metrics"]["gpu"]["compiled_steps"] == 0

    # Exercise actual GPU loader values, including odd-length permutations.
    sample = Path(__file__).with_name("gpu_sampling.rsn").read_text()
    sample = sample.replace("    result =", '''    tensor.save(views,"views.rstensor",true)
    tensor.save(variates,"random.rstensor",true)
    tensor.save(tensor.cast(order,"f32"),"order.rstensor",true)
    result =''')
    read = lambda: {k: tensor(folder/f"{k}.rstensor") for k in ["views", "random", "order"]}
    once(sample, config("compiled", False), "cpu")
    data = read()
    gpu = once(sample, config("compiled", False, True))
    observed = read()
    errors = {k: compare(data[k], observed[k]) for k in data}
    assert sorted(observed["order"][1]) == list(range(17))
    assert errors["order"]["bit_equal"] and errors["random"]["bit_equal"]
    assert errors["views"]["max_abs"] < 1e-6
    report("sampler", False, 0, gpu, cpu=errors)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT/"ReasonRuntime/target/release/reason-runtime-host")
    parser.add_argument("--rounds", type=int, default=12)
    with tempfile.TemporaryDirectory() as folder:
        main(Path(folder), parser.parse_args())
