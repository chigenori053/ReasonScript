"""Verify an installed inference-only runtime on a native CI runner."""

from __future__ import annotations

import argparse
import json
import tempfile
from pathlib import Path

from frontend.computation_ir import lower_program, validate_program
from frontend.computation_ir.optimizer import optimize_program
from frontend.computation_ir.rust_bridge import run_ir
from frontend.language_surface import parse
from toolchain.runtime_platform import architecture_id, native_executable, platform_id

ROOT = Path(__file__).resolve().parents[1]


def verify(prefix: Path, expected_platform: str) -> None:
    target = f"{platform_id()}-{architecture_id()}"
    if target != expected_platform:
        raise RuntimeError(f"expected {expected_platform}, running on {target}")
    host = prefix.resolve() / "bin" / native_executable("reason-runtime-host")
    if not host.is_file():
        raise FileNotFoundError(host)
    cases = {
        "examples/v0_5/009_relation_state_pruning.rsn": {"Answer": 53},
        "canonical_fixtures/issue_9_layernorm_attention/src/main.rsn": {"Answer": True},
        "tests/fixtures/vision_language/vision_pipeline.rsn": None,
    }
    with tempfile.TemporaryDirectory(prefix="cpu runtime ") as directory:
        for file, expected in cases.items():
            ir = optimize_program(
                lower_program(parse((ROOT / file).read_text(encoding="utf-8")))
            )
            if errors := validate_program(ir):
                raise ValueError(errors)
            result = run_ir(
                ir,
                binary=host,
                cwd=Path(directory),
                filesystem_read=False,
                filesystem_write=False,
            )
            if expected is None:
                if result.ok or result.error_code != "VIS-RUN-001":
                    raise RuntimeError(
                        f"{file} should reject vision calls, got {result.error_code}"
                    )
            elif not result.ok or result.calculation_results != expected:
                raise RuntimeError(
                    f"{file} returned {result.calculation_results} ({result.error_code})"
                )
    print(json.dumps({"target": target, "cpu": "pass", "tests": len(cases)}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("prefix", type=Path)
    parser.add_argument("target")
    args = parser.parse_args()
    verify(args.prefix, args.target)
