"""Check host and package conventions without changing the machine's OS."""

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

from toolchain.install_update.platform import adapter_for, current_adapter
from toolchain.runtime_platform import (
    architecture_id,
    install_root,
    native_executable,
    platform_id,
)


@pytest.mark.parametrize(
    "system,machine,target,arch,suffix",
    [
        ("Darwin", "arm64", "macos", "arm64", ""),
        ("Linux", "X86_64", "linux", "x86_64", ""),
        ("Windows", "AMD64", "windows", "x86_64", ".exe"),
        ("win32", "x64", "windows", "x86_64", ".exe"),
        ("Linux", "aarch64", "linux", "arm64", ""),
    ],
)
def test_host_and_legacy_platform_names(
    monkeypatch, system, machine, target, arch, suffix
):
    monkeypatch.setattr("platform.system", lambda: system)
    monkeypatch.setattr("platform.machine", lambda: machine)
    assert current_adapter() == adapter_for(target, arch)
    assert platform_id(system) == target
    assert architecture_id(machine) == arch
    assert (
        native_executable("reason-runtime-host", target)
        == "reason-runtime-host" + suffix
    )


def test_install_home_precedence(tmp_path, monkeypatch):
    monkeypatch.delenv("REASONSCRIPT_HOME", raising=False)
    monkeypatch.setenv("LOCALAPPDATA", str(tmp_path))
    assert install_root("windows") == tmp_path / "ReasonScript"
    assert install_root("macos") == Path.home() / ".reasonscript"
    monkeypatch.setenv("REASONSCRIPT_HOME", str(tmp_path / "custom home"))
    for os_id in ("macos", "linux", "windows"):
        assert install_root(os_id) == (tmp_path / "custom home").resolve()


def test_windows_launcher_bytes(tmp_path):
    (tmp_path / "bin").mkdir()
    adapter = adapter_for("windows", "x86_64")
    wrapper = adapter.write_launcher(
        tmp_path, r"C:\100%\python.exe", tmp_path / "bin/reason-launcher.py"
    )
    assert wrapper.name == "reason.cmd"
    assert (
        wrapper.read_bytes()
        == b'@echo off\r\n"C:\\100%%\\python.exe" "%~dp0reason-launcher.py" %*\r\n'
    )


def test_real_launcher_preserves_arguments(tmp_path):
    adapter = current_adapter()
    root = tmp_path / ("install space" if os.name == "nt" else "space ' $HOME")
    (root / "bin").mkdir(parents=True)
    script = root / "bin/reason-launcher.py"
    script.write_text(
        "import json, sys\nprint(json.dumps(sys.argv[1:]))\n", encoding="utf-8"
    )
    wrapper = adapter.write_launcher(root, sys.executable, script)
    args = ["source file.rsn", "--json", "入力"]
    result = subprocess.run(
        [str(wrapper), *args], cwd=tmp_path, capture_output=True, check=True
    )
    assert json.loads(result.stdout) == args
