"""Compare two GPU hosts, including shuffled AdamW restart and resident state."""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

from gpu_batch import ROOT

HERE = Path(__file__).parent


def main(folder, args):
    source = folder / "train.rsn"
    packet = folder / "cnn.rstensor"
    cmd = [ROOT / "reason", "run", source, "--device", "gpu", "--allow-write", "--allow-read"]

    def env(host, mixed, packed=False, profile=False):
        return dict(os.environ, REASONSCRIPT_RUNTIME_HOST=str(host.resolve()),
                    REASONSCRIPT_GPU_MIXED=str(int(mixed)), REASONSCRIPT_GPU_ACTIVATIONS_F16=str(int(packed)),
                    REASONSCRIPT_GPU_TIMING=str(int(profile)), REASONSCRIPT_NUMERIC_MODE="native-fast")

    def once(program, config):
        source.write_text(program)
        p = subprocess.run(cmd + ["--runtime-only", "--json"], env=config, text=True, capture_output=True)
        response = json.loads(p.stdout)
        assert response["ok"], response["diagnostics"]
        return response["runtime_result"]

    def worker(stack, config):
        return stack.enter_context(subprocess.Popen(cmd + ["--resident"], env=config, text=True,
                                                   stdin=subprocess.PIPE, stdout=subprocess.PIPE))

    def run(process, line="run"):
        t = time.perf_counter()
        print(line, file=process.stdin, flush=True)
        doc = json.loads(process.stdout.readline())
        ms = (time.perf_counter() - t) * 1000
        assert doc["ok"], doc
        return ms, doc.get("runtime_result")

    def report(mode, phase, mixed, result, **extra):
        print(json.dumps(dict(mode=mode, phase=phase, mixed=mixed, result=result["result"],
                              gpu=result["runtime_metrics"]["gpu"], **extra)), flush=True)

    model = (HERE / "gpu_multilayer.rsn").read_text()
    stream = (HERE / "gpu_continue.rsn").read_text()
    keep = "    let kept = optimizer.training_keep(weights,step-1,meta,order)"
    save = '''    let snapshot = optimizer.training_checkpoint(weights,step-1,meta,order)
    tensor.save(snapshot,"cnn.rstensor",true)'''
    disk = stream.replace(keep, save)
    fresh = disk[:disk.index("    let saved")] + "    let completed = 0\n" + disk[disk.index("    let epoch"):disk.index("    if completed")] + disk[disk.index("    let step"):]
    resume = disk.replace("optimizer.training_resume()", 'optimizer.training_restore(tensor.load("cnn.rstensor"))')
    hosts = {14: args.baseline, 15: args.host}
    for mixed in (False, True):
        config = env(args.host, mixed)
        full = once(fresh.replace("completed + 17", "completed + 34"), config)
        expected = packet.read_bytes()
        first = once(fresh, config)
        second = once(resume, config)
        assert expected == packet.read_bytes() and second["result"] == full["result"]
        # Fail after staging the second update to check transaction rollback.
        gate = folder / "gate.rstensor"
        gate.write_bytes(expected)
        source.write_text(stream.replace(keep, keep + '\n    let gate = tensor.load("gate.rstensor")\n' + save))
        with ExitStack() as stack:
            p = worker(stack, config)
            assert run(p)[1]["result"] == first["result"]
            gate.unlink()
            print("run", file=p.stdin, flush=True)
            failure = json.loads(p.stdout.readline())
            assert not failure["ok"]
            gate.write_bytes(expected)
            _, live = run(p)
            assert expected == packet.read_bytes() and live["result"] == full["result"]
            assert live["runtime_metrics"]["gpu"]["resident_reuse"]
            assert live["runtime_metrics"]["gpu"]["multi_step_submissions"] > 0
            run(p, "reset")
            assert run(p)[1]["result"] == first["result"]
            print("quit", file=p.stdin, flush=True)
            report("resume", 15, mixed, live, disk_equal=True, live_equal=True, reset=True, rollback=True)

    def compare_resident(program, mixed, packed):
        source.write_text(program)
        with ExitStack() as stack:
            procs = {i: worker(stack, env(h, mixed, packed)) for i, h in hosts.items()}
            for j in range(args.rounds + 1):
                for i in ([14, 15] if j % 2 == 0 else [15, 14]):
                    ms, r = run(procs[i])
                    if not j and i == 14:
                        reference = packet.read_bytes(), r["result"]
                    assert reference == (packet.read_bytes(), r["result"])
                    if i == 15:
                        assert r["runtime_metrics"]["gpu"]["multi_step_submissions"] > 0
                    report("packed" if packed else "cnn", i, mixed, r, ms=ms, warmup=j == 0)
            for p in procs.values():
                print("quit", file=p.stdin, flush=True)

    large = model.replace("2, 8,", "2, 32,").replace("8,8,3,3", "32,32,3,3").replace("step <= 40", "step <= 12")
    for mixed in (False, True):
        compare_resident(model, mixed, False)
    compare_resident(large, True, True)
    for j in range(args.rounds):
        for i in ([14, 15] if j % 2 == 0 else [15, 14]):
            r = once(large, env(hosts[i], True, True, True))
            if not j and i == 14:
                reference = packet.read_bytes(), r["result"]
            assert reference == (packet.read_bytes(), r["result"])
            assert r["runtime_metrics"]["gpu"]["conv_half_gradients"] == 12
            report("kernel", i, True, r)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT / "ReasonRuntime/target/release/reason-runtime-host")
    parser.add_argument("--rounds", type=int, default=8)
    with tempfile.TemporaryDirectory() as tmp:
        main(Path(tmp), parser.parse_args())
