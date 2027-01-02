"""Compile the model suite once for replay by reason-runtime-host alone."""
import argparse
import json
from pathlib import Path

from benchmarks.model_suite import TRAINABLE, compile_model, graph_input, observation


def requests():
    programs = {name: compile_model(name) for name in (*TRAINABLE, "graph")}

    def request(name, entry, **inputs):
        return {
            "schema": "reasonscript-runtime-request/1.0",
            "request_id": name + "-" + entry,
            "operation": "execute",
            "program": programs[name],
            "entry": entry,
            "inputs": inputs,
            "context": {
                "resource_root": ".",
                "capabilities": {
                    "filesystem_read": entry == "Assess" or inputs.get("resume", False),
                    "filesystem_write": entry == "Fit",
                    "network": False,
                },
                "numeric_mode": "compat-reference",
                "limits": {},
                "trace": {"enabled": False},
                "benchmark_metrics": True,
            },
        }

    for name in TRAINABLE:
        for mode, steps, resume in (("train", 32, False), ("reload", 0, True),
                                    ("half", 16, False), ("resume", 16, True)):
            yield name + "-" + mode, request(name, "Fit", steps=steps, resume=resume)
    graph = graph_input()
    yield "graph", request("graph", "Summarize", **graph)
    unit = graph["units"][0]
    for label, row in (("classify", unit), ("invalid", dict(unit, revoked=True))):
        yield "graph-" + label, request("graph", "Classify", unit=row, trusted=graph["trusted"])
    proof = {key: graph[key] for key in ("units", "trusted", "start", "goal", "depth")}
    for label, path in (("verify", ["ab", "bc"]), ("tampered", ["bc", "ab"])):
        yield "graph-" + label, request("graph", "VerifyProof", **proof, path=path)
    yield "graph-derive", request("graph", "Derive", **proof, entities=graph["entities"],
                                  path_budget=100)
    for mode, facts in (("unknown", []), ("verified", [observation()]),
                        ("conflict", [observation(), dict(observation(False), id="counter")])):
        data = dict(subject="sample", revision=1, facts=facts)
        yield "semantic-" + mode, request("mlp", "Decide", **data)
        yield "hybrid-" + mode, request("mlp", "Assess", a=9.0, b=0.2, **data)


def export(directory):
    directory.mkdir(parents=True, exist_ok=False)
    for label, payload in requests():
        (directory / f"{label}.json").write_text(json.dumps(payload), encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    export(parser.parse_args().directory)
