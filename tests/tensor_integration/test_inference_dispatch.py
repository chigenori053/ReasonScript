"""Exercise the compiled package and its Linux adapter across process restarts."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

import pytest

from frontend.computation_ir.rust_bridge import find_binary
from frontend.tensor import TensorRuntime

ROOT = Path(__file__).resolve().parents[2]


@pytest.fixture
def adapter(tmp_path):
    if not sys.platform.startswith("linux") or not all(
        shutil.which(cmd) for cmd in ("jq", "flock", "bash")
    ):
        pytest.skip("Linux adapter needs bash, jq and flock")
    project = tmp_path / "project"
    shutil.copytree(
        ROOT / "benchmarks/inference",
        project,
        ignore=shutil.ignore_patterns("target", ".reason", "__pycache__"),
    )
    subprocess.run([sys.executable, ROOT / "reason", "build"], cwd=project, check=True)
    host = find_binary()
    assert host is not None

    def invoke(*args, data=None, fail=False):
        result = subprocess.run(
            ["bash", project / "run", *args],
            cwd=tmp_path,
            env={**os.environ, "REASONSCRIPT_RUNTIME_HOST": str(host.resolve())},
            input=json.dumps(data),
            text=True,
            capture_output=True,
            timeout=30,
        )
        if fail:
            assert result.returncode != 0
            return
        assert result.returncode == 0, result.stderr
        if result.stdout:
            return json.loads(result.stdout)

    return invoke


def test_memory_restart_and_rejected_writes(tmp_path, adapter):
    path = tmp_path / "memory.json"
    item = dict(label="b", revision=1, evidence="e1", vector=[1.0, 0.0])
    adapter("put", path, data=item)
    adapter("put", path, data={**item, "label": "a"})
    assert adapter("lookup", path, data=[1.0, 0.0])["label"] == "a"
    updated = {**item, "revision": 2, "evidence": "e2", "vector": [0.0, 1.0]}
    adapter("put", path, data=updated)
    before = path.read_bytes()
    for changes in (
        {"revision": 1},
        {"revision": 2},
        {"vector": [0, 0]},
        {"vector": [1]},
        {"evidence": ""},
    ):
        adapter("put", path, data={**item, "revision": 3, **changes}, fail=True)
        assert path.read_bytes() == before
    assert adapter("lookup", path, data=[0.0, 1.0]) == dict(
        label="b", revision=2, evidence="e2", score=1.0
    )
    path.write_text('{"version":1,"records":')
    adapter("put", path, data=item, fail=True)
    assert path.read_text() == '{"version":1,"records":'


def test_dispatch_order_history_and_failed_claim(tmp_path, adapter):
    io = TensorRuntime(resource_root=tmp_path, filesystem_write=True)
    for name, values in {
        "features": [[i] for i in range(513)],
        "first": [[1]],
        "recurrent": [[1]],
        "output": [[1]],
    }.items():
        io.call("tensor.save", io.create(values, "f32"), name + ".rstensor")
    for mode in range(3):
        result = adapter("predict", "2", "true")
        assert result["decision"]["mode"] == mode
        assert result["active_workers"] == 2
        assert result["scores"] == list(range(513))
        assert result["best"] == 512
        assert sum(result["widths"]) == 513
    assert result["widths"] == [128, 128, 128, 32, 32, 32, 32, 1]
    history = tmp_path / ".frontier-513-2-true.json"
    before = history.read_bytes()
    (tmp_path / "output.rstensor").write_bytes(b"corrupted")
    adapter("predict", "2", "true", fail=True)
    assert history.read_bytes() == before


def test_full_snapshot_cross_page_lookup_and_update(tmp_path, adapter):
    path = tmp_path / "full.json"

    def item(index):
        vector = [0.0] * 4096
        vector[index] = 1.0
        return dict(label=f"row-{index:02}", revision=1, evidence="ref", vector=vector)

    path.write_text(json.dumps(dict(version=1, records=[item(i) for i in range(31)])))
    adapter("put", path, data=item(31))
    assert adapter("lookup", path, data=item(31)["vector"])["label"] == "row-31"
    before = path.read_bytes()
    adapter("put", path, data=item(32), fail=True)
    adapter("put", path, data=item(31), fail=True)
    assert path.read_bytes() == before
    adapter("put", path, data={**item(31), "revision": 2, "vector": item(0)["vector"]})
    assert adapter("lookup", path, data=item(0)["vector"])["label"] == "row-00"
    assert len(json.loads(path.read_text())["records"]) == 32
