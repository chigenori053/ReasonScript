#!/usr/bin/env python3
"""Compare two release runtime hosts on 576 writes to an aliased map row."""

import argparse
from pathlib import Path
from statistics import median
import sys
from time import perf_counter

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import run_ir
from frontend.language_surface import parse


def workload(count, alternating):
    aliases = "\n".join(f"let a{i} = m" for i in range(count - 1))
    writes = "\n".join(f"m[0] = {j % 2 if alternating else 'i'}\ni = i + 1" for j in range(24))
    return lower_program(parse(f"""module Demo {{
calculation Answer {{
let m = map {{
0: -1
}}
{aliases}
let i = 0
while i < 576 {{
{writes}
}}
result = m[0]
}}
}}"""))


def compare(hosts, ir, mode, repeats):
    config = dict(mode="delta", change_format="shared", state_hash=mode,
                  checkpoint_interval=1000)
    times = [[], []]
    reference = None
    # Warm each host once, then alternate which one runs first.
    for trial in range(repeats + 1):
        for index in ((0, 1) if trial % 2 else (1, 0)):
            start = perf_counter()
            result = run_ir(ir, binary=hosts[index], trace_enabled=True, trace_config=config)
            elapsed = perf_counter() - start
            if not result.ok:
                raise RuntimeError(result.error_message)
            events = result.metadata["loop_trace"]
            if len(events) != 24 or (reference is not None and events != reference):
                raise RuntimeError("Missing or differing state events")
            reference = events
            if trial:
                times[index].append(elapsed * 1000)
    return [median(samples) for samples in times]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--repeats", type=int, default=7)
    args = parser.parse_args()
    if args.repeats < 1:
        parser.error("--repeats must be positive")
    hosts = [args.baseline.resolve(), args.candidate.resolve()]
    print("aliases hash writes baseline_ms candidate_ms reduction_pct")
    for count in (1, 256, 1024):
        for mode in ("positional", "keyed"):
            for alternating in (False, True):
                ir = workload(count, alternating)
                before, after = compare(hosts, ir, mode, args.repeats)
                print(count, mode, "alternating" if alternating else "increasing",
                      f"{before:.2f} {after:.2f} {100 * (1 - after / before):.1f}", flush=True)


if __name__ == "__main__":
    main()
