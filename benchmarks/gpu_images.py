"""Train a six-layer CNN on original-size MNIST and CIFAR-10 with NumPy scoring.
Use the Keras MNIST NPZ and Toronto CIFAR-10 binary tar.gz. Shards stay
below the VM's element limit. Every shard continues from the last AdamW step.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import time

import numpy as np

from gpu_batch import ROOT, tensor
from gpu_epochs import save

SHARD = 2500
BATCH = 100
LAYERS = "abcdef"


def prepare(folder, dataset, archive):
    def split(images, labels, name):
        for i in range(0, len(images), SHARD):
            x = images[i:i+SHARD].astype(np.float32) / 255
            y = np.eye(10)[labels[i:i+SHARD]].reshape(-1, 10, 1, 1)
            save(folder / f"{name}{i}.rstensor", x)
            save(folder / f"{name}{i}y.rstensor", y)

    if dataset == "mnist":
        with np.load(archive, allow_pickle=False) as z:
            split(z["x_train"][:, None], z["y_train"], "train")
            split(z["x_test"][:, None], z["y_test"], "test")
            return z["x_test"][:, None], z["y_test"]
    with tarfile.open(archive, "r:gz") as z:
        def batch(name):
            with z.extractfile(f"cifar-10-batches-bin/{name}.bin") as f:
                return np.frombuffer(f.read(), np.uint8).reshape(10000, 3073)
        train = np.vstack([batch(f"data_batch_{i}") for i in range(1, 6)])
        test = batch("test_batch")
        split(train[:, 1:].reshape(-1, 3, 32, 32), train[:, 0], "train")
        x = test[:, 1:].reshape(-1, 3, 32, 32)
        split(x, test[:, 0], "test")
        return x, test[:, 0]


def program(channels, start, evaluate=False, *, regularized=False, split="test"):
    lines = []
    epoch_size = 60000 if channels == 1 else 50000
    offset = start % epoch_size
    if start or evaluate:
        lines.append('let state = optimizer.adamw_restore(tensor.load("model.rstensor"))')
    dims = [channels, 16, 32, 48, 64, 64, 10]
    for i, w in enumerate(LAYERS):
        kernel = 3 if i < 5 else 1
        shape = [dims[i+1], dims[i], kernel, kernel]
        scale = (2 / (dims[i] * kernel**2))**0.5
        value = f'tensor.random_normal({shape},0.0,{scale:.9f},42,{i+1},"f32")'
        if start or evaluate:
            value = f"state[{3*i+1}]"
        if evaluate:
            lines.append(f"let {w} = {value}")
            continue
        lines.append(f"let {w} = tensor.parameter({value})")
        for j, prefix in enumerate("mv"):
            init = f"state[{3*i+2+j}]" if start else f'tensor.zeros({shape},"f32")'
            lines.append(f"let {prefix}{w} = {init}")
    if regularized:
        lines += ['let scale = tensor.ones([16],"f32")', 'let shift = tensor.zeros([16],"f32")']
        if evaluate:
            lines.append("let fused = optimizer.fold_batch_norm(a,state[19],scale,shift,shift,0.00001)")
    if evaluate:
        lines.extend([f'let dataset = tensor.load("{split}{offset}.rstensor")',
                      f'let expected = tensor.load("{split}{offset}y.rstensor")'])
        lines.extend(["let cursor = 0", "let total = 0.0", "while cursor < 2500 {",
                      "  let images = tensor.narrow(dataset,0,cursor,500)",
                      "  let targets = tensor.narrow(expected,0,cursor,500)"])
        x = "images"
    else:
        lines.extend([f'let dataset = tensor.load("train{offset}.rstensor")',
                      f'let labels = tensor.load("train{offset}y.rstensor")',
                      'let step = tensor.scalar(state[0])+1' if start else 'let step = 1',
                      f'while step <= {(start+SHARD)//BATCH} {{'])
        for name, source in [("batch", "dataset"), ("targets", "labels")]:
            lines.append(f"  let {name} = tensor.narrow({source},0,((step-1)%{SHARD//BATCH})*{BATCH},{BATCH})")
        x = "batch"
    body = []
    if regularized:
        options = "0,0,0.0,0" if evaluate else "42,step,0.5,4"
        body.append(f"let clean = optimizer.training_image({x},{options},0.48,0.25)")
        x = "clean"
    for i, w in enumerate(LAYERS):
        stride = 2 if i == 0 else 1
        pad = int(i < 4)
        if regularized and not evaluate and i == 5:
            body.append(f"let dropped = optimizer.training_dropout({x},157,step,0.2)")
            x = "dropped"
        params = "fused[0],fused[1]" if regularized and evaluate and i == 0 else f"{w},null"
        body.append(f"let z{w} = tensor.conv2d({x},{params},[{stride},{stride}],[{pad},{pad}],[1,1],1)")
        x = "z" + w
        if regularized and not evaluate and i == 0:
            body.append("let normalized = optimizer.training_batch_norm(za,scale,shift,0.00001)")
            x = "normalized"
        if i < 5:
            body.append(f"let r{w} = tensor.relu({x})")
            x = "r" + w
        if i in (1, 3) or (i == 4 and channels == 3):
            body.append(f"let p{w} = tensor.avg_pool2d({x},[2,2],[2,2],[0,0])")
            x = "p" + w
    body.extend(["let probs = tensor.softmax(zf,1)", "let logs = tensor.log(probs)",
                 "let terms = tensor.multiply(logs,targets)", "let sums = tensor.sum(terms,[1,2,3])",
                 "let nll = tensor.negate(sums)", "let loss = tensor.mean(nll)"])
    if evaluate:
        lines += ["  " + line for line in body]
        lines += ['  tensor.save(zf,string.concat(string.concat("scores",string.from_int(cursor)),".rstensor"),true)',
                  '  total = total + tensor.scalar(loss)', '  cursor = cursor + 500', '}', 'result = total / 5.0']
    else:
        rate = "rate" if regularized else "0.0015"
        body.append("let g = tensor.grad(loss,[a,b,c,d,e,f])")
        for i, w in enumerate(LAYERS):
            body.append(f"let n{w} = optimizer.adamw({w},g[{i}],m{w},v{w},step,{rate},0.9,0.999,0.00001,0.01)")
        for i, w in enumerate(LAYERS):
            body.extend([f"m{w} = optimizer.adam_moment1(g[{i}],m{w},0.9)",
                         f"v{w} = optimizer.adam_moment2(g[{i}],v{w},0.999)"])
        for w in LAYERS:
            body.append(f'{w} = tensor.parameter(tensor.cast(n{w},"f32"))')
        packet = ",".join(f"{w},m{w},v{w}" for w in LAYERS)
        lines += ["  " + line for line in body]
        lines += ["  step = step + 1", "}", f"let saved = optimizer.adamw_checkpoint([{packet}],step-1)",
                  'tensor.save(saved,"model.rstensor",true)', 'result = tensor.scalar(tensor.mean(f))']
    return "module LargeCNN {\n  calculation Run -> float {\n    " + "\n    ".join(lines) + "\n  }\n}\n"


def request(folder, host, source, mixed, repeats=0, filename="cnn.rsn", storage_half=None):
    path = folder / filename
    path.write_text(source)
    env = dict(os.environ, REASONSCRIPT_RUNTIME_HOST=str(host.resolve()),
               REASONSCRIPT_NUMERIC_MODE="native-fast", REASONSCRIPT_GPU_MIXED=str(int(mixed)),
               REASONSCRIPT_GPU_ACTIVATIONS_F16=str(int(mixed)), REASONSCRIPT_GPU_FUSE_DW="0",
               REASONSCRIPT_GPU_CACHE_MIB="192", REASONSCRIPT_GPU_TIMING="0")
    if storage_half is not None:
        env["REASONSCRIPT_GPU_STORAGE_F16"] = str(int(storage_half))
    cmd = [ROOT / "reason", "run", path, "--allow-read", "--allow-write", "--device", "gpu", "--resident"]
    with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env) as worker:
        try:
            for _ in range(repeats+1):
                start = time.perf_counter()
                print("run", file=worker.stdin, flush=True)
                response = json.loads(worker.stdout.readline())
                ms = 1000 * (time.perf_counter()-start)
                assert response["ok"], response
                r = response["runtime_result"]
                yield ms, r["runtime_metrics"]["gpu"], r["result"]
        finally:
            if worker.poll() is None:
                print("quit", file=worker.stdin, flush=True)


def train(folder, channels, host, epochs, rounds):
    size = 60000 if channels == 1 else 50000
    packet = folder / "model.rstensor"
    for mixed in (False, True):
        for j, (ms, g, _) in enumerate(request(folder, host, program(channels, 0), mixed, rounds)):
            assert g["compiled_steps"] == SHARD // BATCH
            state = hashlib.sha256(packet.read_bytes()).hexdigest()
            if not j:
                ref = state
            assert state == ref
            print(json.dumps(dict(host=host.name, channels=channels, mixed=mixed, repeat=j,
                                  ms=ms, state=state, gpu=g)), flush=True)
    for epoch in range(epochs):
        for offset in range(0, size, SHARD):
            start = epoch*size + offset
            if start == 0:
                continue
            [(ms, g, _)] = request(folder, host, program(channels, start), True)
            assert g["compiled_steps"] == SHARD // BATCH
            print(json.dumps(dict(host=host.name, channels=channels, start=start, ms=ms,
                                  state=hashlib.sha256(packet.read_bytes()).hexdigest(),
                                  compiled=g["compiled_steps"])), flush=True)
        (folder / f"{host.name}-{epoch}.rstensor").write_bytes(packet.read_bytes())


def evaluate(folder, channels, host, epoch):
    (folder / "model.rstensor").write_bytes((folder / f"{host.name}-{epoch}.rstensor").read_bytes())
    scores, losses = [], []
    for offset in range(0, 10000, SHARD):
        [(_, _, ce)] = request(folder, host, program(channels, offset, True), False)
        losses.append(ce)
        scores.extend(np.asarray(tensor(folder / f"scores{j}.rstensor")[1]).reshape(-1, 10)
                      for j in range(0, SHARD, 500))
    return np.vstack(scores), float(np.mean(losses))


def reference(images, state, stats=None):
    """Independent FP64 NCHW inference with FP32 master weights."""
    x = images.astype(np.float64)
    pos = 6
    for i in range(len(LAYERS)):
        assert state[pos] == 4
        shape = tuple(map(int, state[pos+1:pos+5]))
        n = int(np.prod(shape))
        weights = np.asarray(state[pos+6:pos+6+n]).reshape(shape[0], -1)
        pos += 5 + 3*(1+n)
        if i < 4:
            x = np.pad(x, ((0, 0), (0, 0), (1, 1), (1, 1)))
        step = 2 if i == 0 else 1
        views = np.lib.stride_tricks.sliding_window_view(x, shape[2:], axis=(2, 3))
        views = views[:, :, ::step, ::step]
        batch, _, h, w = views.shape[:4]
        patches = views.transpose(0, 2, 3, 1, 4, 5).reshape(batch*h*w, -1)
        x = (patches @ weights.T).reshape(batch, h, w, -1).transpose(0, 3, 1, 2)
        if i == 0 and stats is not None:
            mean, variance = stats[:, None, :, None, None]
            x = (x - mean) / np.sqrt(variance + 1e-5)
        if i < 5:
            x = np.maximum(0, x)
        if i in (1, 3) or (i == 4 and images.shape[1] == 3):
            h, w = h//2, w//2
            x = x[:, :, :2*h, :2*w].reshape(batch, -1, h, 2, w, 2).mean((3, 5))
    assert pos == len(state)
    return x.reshape(-1, 10)


def check(folder, host, epoch, images, labels, scores, ce):
    packet = folder / f"{host.name}-{epoch}.rstensor"
    state = tensor(packet)[1]
    cpu = np.vstack([reference(chunk, state) for chunk in np.split(images, 100)])
    cpu_ce = np.mean(np.logaddexp.reduce(cpu, axis=1) - cpu[np.arange(len(labels)), labels])
    error = float(np.max(np.abs(scores-cpu)))
    assert error < 1e-3 and abs(ce-cpu_ce) < 1e-4
    print(json.dumps(dict(host=host.name, epoch=epoch+1, channels=images.shape[1], ce=ce,
                          correct=int(np.sum(scores.argmax(1) == labels)), size=len(labels),
                          cpu_max_abs=error, cpu_ce=float(cpu_ce),
                          cpu_agreement=float(np.mean(scores.argmax(1) == cpu.argmax(1))))), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("mnist", type=Path)
    parser.add_argument("cifar", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT/"ReasonRuntime/target/release/reason-runtime-host")
    parser.add_argument("--epochs", type=int, default=2)
    parser.add_argument("--rounds", type=int, default=3)
    args = parser.parse_args()
    if args.epochs < 1 or args.rounds < 1:
        parser.error("epochs and rounds must be positive")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for name, archive in [("mnist", args.mnist), ("cifar", args.cifar)]:
            folder = root / name
            folder.mkdir()
            x, y = prepare(folder, name, archive)
            images = x.astype(np.float32) / 255
            channels = x.shape[1]
            for host, tag in [(args.baseline, "baseline"), (args.host, "current")]:
                # Keep result names distinct even for two 'reason-runtime-host' binaries.
                binary = root / tag
                if not binary.exists():
                    binary.symlink_to(host.resolve())
                train(folder, channels, binary, args.epochs, args.rounds)
                for epoch in range(args.epochs):
                    scores, ce = evaluate(folder, channels, binary, epoch)
                    check(folder, binary, epoch, images, y, scores, ce)
                    ref = folder / f"baseline-{epoch}"
                    if tag == "baseline":
                        np.save(ref, scores)
                    else:
                        assert ref.with_suffix(".rstensor").read_bytes() == (folder / f"current-{epoch}.rstensor").read_bytes()
                        assert np.array_equal(scores, np.load(ref.with_suffix(".npy")))


if __name__ == "__main__":
    main()
