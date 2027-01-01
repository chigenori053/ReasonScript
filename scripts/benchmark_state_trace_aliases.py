#!/usr/bin/env python3
"""Compare two release runtime hosts on 576 writes to aliased rows or maps."""

import argparse
from pathlib import Path
from statistics import median
import sys
from time import perf_counter

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import iter_resolved_state_events, run_ir
from frontend.language_surface import parse


def workload(count, alternating, rows):
    aliases = "\n".join(f"let a{i} = m" for i in range(count - 1))
    writes = "\n".join(f"m[{j % rows}] = {j % 2 if alternating else 'i'}\ni = i + 1" for j in range(24))
    return lower_program(parse(f"""module Demo {{
calculation Answer {{
let m = map {{
0: -1
1: -1
2: -1
3: -1
}}
{aliases}
let i = 0
while i < 576 {{
{writes}
}}
result = m[0]
}}
}}"""))


def collections(count, maps):
    definitions = []
    for k in range(maps):
        definitions.append(f"let m{k} = map {{\n0: -1\n}}")
        definitions.extend(f"let a{k}_{i} = m{k}" for i in range(count - 1))
    writes = [f"m{j % maps}[0] = i\ni = i + 1" for j in range(24)]
    body = "\n".join([*definitions, "let i = 0", "while i < 576 {", *writes, "}", "result = m0[0]"])
    return lower_program(parse(f"module Demo {{\ncalculation Answer {{\n{body}\n}}\n}}"))


def compare(hosts, ir, mode, repeats, candidate_format="shared"):
    config = dict(mode="delta", change_format="shared", state_hash=mode,
                  checkpoint_interval=1000)
    times = [[], []]
    references = [None, None]
    sizes = [0, 0]
    # Warm each host once, then alternate which one runs first.
    for trial in range(repeats + 1):
        for index in ((0, 1) if trial % 2 else (1, 0)):
            config["change_format"] = candidate_format if index else "shared"
            start = perf_counter()
            result = run_ir(ir, binary=hosts[index], trace_enabled=True, trace_config=config)
            elapsed = perf_counter() - start
            if not result.ok:
                raise RuntimeError(result.error_message)
            events = result.metadata["loop_trace"]
            if len(events) != 24 or (trial and events != references[index]):
                raise RuntimeError("Missing or nondeterministic state events")
            if not trial:
                references[index] = events
                sizes[index] = result.metadata["runtime_metrics"]["trace_bytes"]
            if trial:
                times[index].append(elapsed * 1000)
    # Group boundaries and JSON Pointer prefixes may differ between hosts.
    # Check every expanded edit and state hash outside the timed region.
    for left, right in zip(*map(iter_resolved_state_events, references), strict=True):
        if left != right:
            raise RuntimeError("Differing expanded state events")
    return [median(samples) for samples in times], sizes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--repeats", type=int, default=7)
    parser.add_argument("--dictionary", action="store_true",
                        help="Compare shared against dictionary on alternating maps")
    args = parser.parse_args()
    if args.repeats < 1:
        parser.error("--repeats must be positive")
    hosts = [args.baseline.resolve(), args.candidate.resolve()]
    dimension = "maps" if args.dictionary else "rows"
    print(f"aliases hash {dimension} writes baseline_ms candidate_ms reduction_pct "
          "baseline_bytes candidate_bytes byte_reduction_pct")
    for count in (1, 256, 1024):
        for mode in ("positional", "keyed"):
            cases = [(1, False), (2, False), (4, False)]
            if not args.dictionary:
                cases.append((1, True))
            for width, alternating in cases:
                ir = collections(count, width) if args.dictionary else workload(count, alternating, width)
                fmt = "dictionary" if args.dictionary else "shared"
                (before, after), (old, new) = compare(hosts, ir, mode, args.repeats, fmt)
                print(count, mode, width, "alternating" if alternating else "increasing",
                      f"{before:.2f} {after:.2f} {100 * (1 - after / before):.1f}",
                      old, new, f"{100 * (1 - new / old):.1f}", flush=True)


if __name__ == "__main__":
    main()
