"""Resident CIFAR-10 training with a one-shard lookahead and GPU AdamW state."""
from gpu_images import LAYERS, BATCH, SHARD, program, prepare, request, check, evaluate
from pathlib import Path
import argparse
import json
import tempfile
import numpy as np


def worker(epochs=10, baseline=False, *, regularized=False):
    base = program(3, 0, regularized=regularized)
    rows = 45000 if regularized else 50000
    steps = rows // BATCH
    shards = rows // SHARD
    header = base[:base.index("    let dataset")]
    restore = []
    for i, w in enumerate(LAYERS):
        restore.extend([f"{w} = tensor.parameter(state[{3*i+7}])", f"m{w} = state[{3*i+8}]",
                        f"v{w} = state[{3*i+9}]"])
    packet = ",".join(f"{w},m{w},v{w}" for w in LAYERS)
    if regularized:
        # Save EMA as a non-trainable tensor with zero moments.
        header += '    let stats = tensor.zeros([2,16],"f32")\n    let blank = tensor.zeros([2,16],"f32")\n'
        restore.append("stats = state[25]")
        packet += ",stats,blank,blank"
    header += """    let state = optimizer.training_resume()
    let completed = tensor.scalar(state[0])
    let epoch = 0
    let cursor = 0
    if completed > 0 {
      epoch = tensor.scalar(state[1])
      cursor = tensor.scalar(state[2])
      """ + "\n      ".join(restore) + """
      if completed % EPOCH_STEPS == 0 {
        let packet = optimizer.adamw_checkpoint([""" + packet + """],completed)
        tensor.save(packet,"model.rstensor",true)
      }
    }
    let offset = (completed*100)%ROWS
    let following = (offset+2500)%ROWS
    let src = string.concat("train",string.from_int(offset))
    let dst = string.concat("train",string.from_int(following))
    let dataset = optimizer.training_stream(string.concat(src,".rstensor"),string.concat(dst,".rstensor"))
    let labels = optimizer.training_stream(string.concat(src,"y.rstensor"),string.concat(dst,"y.rstensor"))
    let order = tensor.create(ORDER,"i32")
    let step = completed + 1
    let limit = completed + 25
    if completed == FINAL_STEP {
      limit = completed
    } else {
      cursor = cursor + 1
      if cursor == SHARDS {
        epoch = epoch + 1
        cursor = 0
      }
    }
"""
    header = (header.replace("FINAL_STEP", str(epochs*steps)).replace("ROWS", str(rows))
              .replace("SHARDS", str(shards)).replace("EPOCH_STEPS", str(steps))
              .replace("ORDER", str(list(range(shards)))))
    if regularized:
        milestones = [int(epochs*f)*steps for f in (0.6, 0.85)]
        header += f"    let rate = optimizer.learning_rate(completed,{milestones},[0.0015,0.00045,0.00012])\n"
    if baseline:
        for suffix in (".rstensor", "y.rstensor"):
            header = header.replace(f'optimizer.training_stream(string.concat(src,"{suffix}"),string.concat(dst,"{suffix}"))',
                                    f'tensor.load(string.concat(src,"{suffix}"))')
    loop = base[base.index("    while step"):base.index("    let saved")].replace("step <= 25", "step <= limit")
    if regularized:
        # Estimate population statistics on clean data from this training shard.
        loop += """    let calibration = optimizer.training_image(tensor.narrow(dataset,0,0,100),0,0,0.0,0,0.48,0.25)
    let features = tensor.conv2d(calibration,a,null,[2,2],[1,1],[1,1],1)
    let updated = optimizer.running_stats(features,stats,0.8)
"""
        packet = packet.replace(",stats,", ",updated,")
    return header + loop + """    let kept = optimizer.training_keep([""" + packet + """],step-1,[epoch,cursor,1,42,step],order)
    result = tensor.scalar(tensor.mean(f))
  }
}
"""


def run(folder, host, epochs, baseline=None):
    """Alternate two workers for the first epoch and compare their full state."""
    per_epoch = 50000 // SHARD
    workers = {"current": request(folder, host, worker(epochs), True, epochs*per_epoch, "stream.rsn")}
    if baseline:
        workers["baseline"] = request(folder, baseline, worker(1, True), True, per_epoch, "reference.rsn")
    try:
        for i in range(epochs*per_epoch+1):
            for tag in list(workers)[::1 if i%2 == 0 else -1]:
                ms, gpu, result = next(workers[tag])
                print(json.dumps(dict(mode=tag, shard=i, ms=ms, gpu=gpu, result=result)), flush=True)
                if tag == "current" and i < epochs*per_epoch:
                    assert gpu["compiled_steps"] == SHARD // BATCH
                if i and i % per_epoch == 0:
                    name = host.name if tag == "current" else "reference"
                    (folder / f"{name}-{i//per_epoch-1}.rstensor").write_bytes((folder / "model.rstensor").read_bytes())
            if baseline and i == per_epoch:
                workers.pop("baseline").close()
                assert (folder/"reference-0.rstensor").read_bytes() == (folder/f"{host.name}-0.rstensor").read_bytes()
    finally:
        for gen in workers.values():
            gen.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("host", type=Path)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--epochs", type=int, default=10)
    args = parser.parse_args()
    if args.epochs < 1:
        parser.error("epochs must be positive")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        x, labels = prepare(root, "cifar", args.archive)
        images = x.astype(np.float32)/255
        run(root, args.host, args.epochs, args.baseline)
        for epoch in range(args.epochs):
            scores, loss = evaluate(root, 3, args.host, epoch)
            check(root, args.host, epoch, images, labels, scores, loss)
