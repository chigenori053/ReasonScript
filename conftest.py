import json
from pathlib import Path
import subprocess

import pytest


collect_ignore_glob = ["toolchain/*.py", "reason"]


@pytest.fixture(scope="module")
def compiler():
    runtime = Path(__file__).resolve().parent / "ReasonRuntime"
    build = subprocess.run(
        ["cargo", "build", "--locked", "-p", "reasonscript-compiler-core",
         "--message-format=json-render-diagnostics"],
        cwd=runtime, text=True, stdout=subprocess.PIPE, check=True,
    )
    return next(item["executable"] for item in map(json.loads, build.stdout.splitlines())
                if item.get("executable") and item["target"]["name"] == "reason-compiler")
