"""Cross-entry compatibility tests for the native compilation paths."""
import os
from pathlib import Path


from frontend.computation_ir import rust_bridge
from scripts import test_platform
from scripts.runtime_build import distribution_build, distribution_target
from toolchain import build_cmd, compiled_ir, runtime_dispatch
from toolchain.calculation_cache import compile_calculation
from toolchain.cluster_runtime_cmd import _computation_ir
from toolchain.pipeline import compile_package_sources
from toolchain.source_routing import source_route
from toolchain.workspace import DependencyEdge, PackageGraph, PackageNode

SOURCE = """module Sample {
  calculation Main {
    result = 40 + 2
  }
}
"""


def test_graph_precedes_package_and_import_requires_package(tmp_path):
    (tmp_path / "reason.toml").touch()
    src = tmp_path / "src"
    src.mkdir()
    path = src / "main.rsn"
    path.write_text(SOURCE)
    assert source_route(path, entry=None) == ("standalone", None)
    assert source_route(path, entry="Main") == ("package", tmp_path)
    path.write_text("  import crossrun.model\n")
    assert source_route(path, entry=None) == ("package", tmp_path)
    path.write_text(SOURCE)
    (src / "other.rsn").touch()
    assert source_route(path, entry=None) == ("package", tmp_path)
    path.write_text('module Graph {\n query graph summary;\n}\n')
    assert source_route(path, entry="Main") == ("graph", None)


def test_package_standalone_cluster_and_cached_ir_agree(tmp_path, monkeypatch):
    (tmp_path / "reason.toml").write_text('[package]\nname="sample"\nversion="0.1.0"\n')
    path = tmp_path / "src/main.rsn"
    path.parent.mkdir()
    path.write_text(SOURCE)
    assert build_cmd.run(tmp_path) == 0
    expected = compiled_ir.load(tmp_path)
    assert _computation_ir(path) == expected
    program = compile_package_sources([(SOURCE, path)]).surface_ast
    monkeypatch.setattr(runtime_dispatch, "execute_rust_ir", lambda ir, *args, **kwargs: ir)
    assert runtime_dispatch.execute_rust_program(program, tmp_path, False, False) == expected
    monkeypatch.setenv("REASONSCRIPT_IR_CACHE_DIR", str(tmp_path / "private"))
    ir, origin = compile_calculation(SOURCE, "normal")
    assert origin == "miss" and ir == expected
    previous = (SOURCE, "normal", ir)
    assert compile_calculation(SOURCE, "normal", previous) == (expected, "memory")
    if os.name == "posix":
        assert compile_calculation(SOURCE, "normal") == (expected, "disk")
    changed, origin = compile_calculation(SOURCE.replace("40", "41"), "normal", previous)
    assert origin == "miss" and changed != expected


def test_dependency_roots_preserve_build_identity_order(tmp_path):
    packages = tuple(PackageNode(name, "1", tmp_path / name, None) for name in "zyxa")
    edges = tuple(DependencyEdge(a, b, "1") for a, b in ("zy", "zx", "xa", "ya"))
    graph = PackageGraph(packages, edges, ("a", "x", "y", "z"))
    assert graph.dependency_roots("z") == tuple(tmp_path / name for name in "axy")
    assert graph.dependency_roots("a") == ()


def test_ci_host_is_scoped_to_checkout_and_never_falls_back(tmp_path, monkeypatch):
    monkeypatch.delenv("REASONSCRIPT_RUNTIME_HOST", raising=False)
    monkeypatch.delenv("REASONSCRIPT_HOME", raising=False)
    monkeypatch.setattr(rust_bridge, "_DISTRIBUTION_ROOT", tmp_path)
    monkeypatch.setattr(rust_bridge, "_CRATE_ROOT", tmp_path / "ReasonRuntime")
    monkeypatch.setenv("_REASONSCRIPT_TEST_ROOT", str(tmp_path))
    name = rust_bridge.binary_name()
    dev = tmp_path / "ReasonRuntime/target/release" / name
    dev.parent.mkdir(parents=True)
    dev.touch()
    assert rust_bridge.find_binary() is None
    monkeypatch.setattr(test_platform, "_has", lambda _: True)
    build, = test_platform._native_runtime_host_build_steps()
    output = build.command[build.command.index("--target-dir") + 1]
    ci = tmp_path / "ReasonRuntime" / output / "debug" / name
    ci.parent.mkdir(parents=True)
    ci.touch()
    assert rust_bridge.find_binary() == ci
    monkeypatch.setenv("REASONSCRIPT_RUNTIME_HOST", str(dev))
    assert rust_bridge.find_binary() == dev
    monkeypatch.delenv("REASONSCRIPT_RUNTIME_HOST")
    installed = tmp_path / "installed"
    monkeypatch.setattr(rust_bridge, "_DISTRIBUTION_ROOT", installed)
    packaged = installed / "bin" / name
    packaged.parent.mkdir(parents=True)
    packaged.touch()
    assert rust_bridge.find_binary() == packaged
    command = distribution_build("cargo", tmp_path)
    target = Path(command[command.index("--target-dir") + 1])
    assert target == distribution_target(tmp_path)
    assert target not in dev.parents and target not in ci.parents


def test_ci_host_selection_across_execution_and_validation(tmp_path, monkeypatch):
    from toolchain.cluster_runtime_cmd import _runtime_context
    from toolchain.distribution_validation import _runtime_host_binary

    root = tmp_path / "checkout"
    project = tmp_path / "project"
    crate = root / "ReasonRuntime"
    name = rust_bridge.binary_name()
    monkeypatch.setattr(rust_bridge, "_DISTRIBUTION_ROOT", root)
    monkeypatch.setattr(rust_bridge, "_CRATE_ROOT", crate)
    monkeypatch.setenv("_REASONSCRIPT_TEST_ROOT", str(root))
    monkeypatch.delenv("REASONSCRIPT_RUNTIME_HOST", raising=False)
    monkeypatch.setenv("REASONSCRIPT_HOME", str(tmp_path / "home"))
    dev = crate / "target/release" / name
    for path in (dev, crate / "target/debug" / name, project / "bin" / name,
                 tmp_path / "home/current/bin" / name):
        path.parent.mkdir(parents=True)
        path.touch()
    monkeypatch.setattr(rust_bridge.shutil, "which", lambda _: str(dev))

    def selected():
        context = _runtime_context(project, project / "main.rsn")
        return rust_bridge.find_binary(), context["host"], _runtime_host_binary(root)

    assert selected() == (None, None, None)
    ci = crate / "target/ci/debug" / name
    ci.parent.mkdir(parents=True)
    ci.touch()
    assert selected() == (ci, str(ci), ci)
    monkeypatch.setenv("REASONSCRIPT_RUNTIME_HOST", str(dev))
    assert selected() == (dev, str(dev), ci)


def test_staged_runtime_validation_is_local_to_distribution(tmp_path, monkeypatch):
    from toolchain.distribution_validation import _runtime_host_binary

    name = rust_bridge.binary_name()
    checkout = tmp_path / "checkout"
    staged = tmp_path / "staged"
    external = checkout / "ReasonRuntime/target/ci/debug" / name
    external.parent.mkdir(parents=True)
    external.touch()
    monkeypatch.setenv("_REASONSCRIPT_TEST_ROOT", str(checkout))
    monkeypatch.setenv("REASONSCRIPT_RUNTIME_HOST", str(external))
    monkeypatch.setattr(rust_bridge.shutil, "which", lambda _: str(external))
    assert _runtime_host_binary(staged) is None
    packaged = staged / "bin" / name
    packaged.parent.mkdir(parents=True)
    packaged.touch()
    assert _runtime_host_binary(staged) == packaged


def test_validation_uses_ci_sibling_binaries_before_other_tests_build_them(tmp_path, monkeypatch):
    from toolchain import distribution_validation as validation

    monkeypatch.setenv("_REASONSCRIPT_TEST_ROOT", str(tmp_path))
    target = tmp_path / "ReasonRuntime/target"
    for name, locate in (
        ("reason-geometry", validation._geometry_binary),
        ("reason-vision", validation._vision_binary),
        ("reasonunit-runtime-native", validation._reasonunit_binary),
    ):
        filename = name + (".exe" if os.name == "nt" else "")
        dev = target / "debug" / filename
        dev.parent.mkdir(parents=True, exist_ok=True)
        dev.touch()
        assert locate(tmp_path) is None
        ci = target / "ci/debug" / filename
        ci.parent.mkdir(parents=True, exist_ok=True)
        ci.touch()
        assert locate(tmp_path) == ci
