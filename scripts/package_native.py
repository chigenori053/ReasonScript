"""Build one CPU-only release for the current host, then verify its archive."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import tarfile
import tempfile
import zipfile

from benchmarks.classifier.data import CASES, config, generate

ROOT = Path(__file__).resolve().parents[1]
WINDOWS = os.name == "nt"
EXE = "reason-native.exe" if WINDOWS else "reason-native"
TARGETS = {("Darwin", "arm64"): "macos-arm64", ("Linux", "x86_64"): "linux-x86_64",
           ("Windows", "amd64"): "windows-x86_64"}


def build():
    runtime = ROOT / "ReasonRuntime"
    target = runtime / "target/native-dist"
    # Keep checkout paths, Cargo cache names and debug information out of releases.
    paths = [ROOT, Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")), Path.home()]
    flags = [f"--remap-path-prefix={p}=/{label}" for p, label in zip(paths, ("src", "cargo", "home"))]
    env = dict(os.environ, CARGO_ENCODED_RUSTFLAGS="\x1f".join(flags),
               CARGO_PROFILE_RELEASE_STRIP="symbols")
    subprocess.run(["cargo", "build", "--locked", "--offline", "--release",
                    "--target-dir", target, "-p", "reason-native"], cwd=runtime, env=env, check=True)
    binary = target / "release" / EXE
    data = binary.read_bytes()
    for path in paths:
        if any(prefix.encode() in data for prefix in (str(path), path.as_posix())):
            raise ValueError("build path leaked into binary")
    return binary


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def files(root):
    return sorted(p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file())


def verify(root):
    rows = (root / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
    expected = {name: checksum for checksum, name in (row.split("  ", 1) for row in rows)}
    if sorted([*expected, "SHA256SUMS"]) != files(root):
        raise ValueError("file set mismatch")
    for name, checksum in expected.items():
        if digest(root / name) != checksum:
            raise ValueError(f"checksum mismatch for {name}")
    if not os.access(root / "bin" / EXE, os.X_OK):
        raise ValueError("missing executable permission")


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")


def stage(root, binary, target):
    for folder in ("bin", "examples", "inputs"):
        (root / folder).mkdir(parents=True)
    shutil.copy2(binary, root / "bin" / EXE)
    for name in ("LICENSE", "VERSION"):
        shutil.copyfile(ROOT / name, root / name)
    shutil.copyfile(ROOT / "docs/guides/native-cli.md", root / "README.md")
    shutil.copyfile(ROOT / "benchmarks/classifier/classifier.rsn", root / "examples/classifier.rsn")
    digits = ROOT / "benchmarks/digits"
    (root / "digits").mkdir()
    for filename in ("k.rsn", "l.rsn", "m.rsn", "n.rsn", "NOTICE.txt", "train.csv", "test.csv",
                     "fit.json", "predict.json", "validation.json", "test.json", "assess.json"):
        shutil.copyfile(digits / filename, root / "digits" / filename)
    fit = json.loads((digits / "fit.json").read_bytes())
    write_json(root / "digits/start.json", dict(fit, max_steps=3))
    write_json(root / "digits/resume.json", dict(fit, resume=True))
    for case in CASES:
        generate(root / "inputs", case)
        for action, data in {
            "train": config(case),
            "start": dict(config(case), max_steps=3),
            "resume": dict(config(case), resume=True),
            "evaluate": dict(dataset=f"{case}.csv", partition="test"),
            "predict": dict(rows=[[0.5, 0.5], [1.4, 0.0]]),
        }.items():
            write_json(root / f"inputs/{case}-{action}.json", data)
    write_json(root / "inputs/assess.json", dict(rows=[[1.4, 0.0]], subject="sample", revision=1, facts=[]))
    models = ROOT / "benchmarks/models"
    for name in ("linear", "multi", "mlp", "conv"):
        shutil.copyfile(models / f"{name}.rsn", root / f"examples/{name}.rsn")
    shutil.copyfile(ROOT / "examples/inference_scale/main.rsn", root / "examples/graph.rsn")
    shutil.copyfile(models / "graph-input.json", root / "inputs/graph-input.json")
    for name, steps, resume in (("train", 32, False), ("reload", 0, True)):
        write_json(root / f"inputs/{name}.json", dict(steps=steps, resume=resume))
    evidence = dict(subject="sample", revision=1, facts=[
        dict(subject="sample", revision=1, positive=True, id="observation")])
    write_json(root / "inputs/evidence.json", evidence)
    write_json(root / "inputs/query.json", dict(evidence, a=9.0, b=0.2, facts=[]))
    versions = json.loads(subprocess.check_output([binary, "version", "--json"]))
    system, arch = target.split("-", 1)
    write_json(root / "manifest.json", dict(versions, os=system, architecture=arch,
               files=sorted(files(root) + ["SHA256SUMS", "manifest.json"])))
    (root / "SHA256SUMS").write_text("".join(
        f"{digest(root / name)}  {name}\n" for name in files(root)), encoding="utf-8")


def package(out):
    target = TARGETS[platform.system(), platform.machine().lower()]
    binary = build()
    version = (ROOT / "VERSION").read_text().strip()
    name = f"reasonscript-native-{version}-{target}"
    out.mkdir(parents=True, exist_ok=True)
    archive = out / (name + (".zip" if WINDOWS else ".tar.gz"))
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp) / "reasonscript-native"
        stage(root, binary, target)
        if WINDOWS:
            with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as z:
                for item in files(root):
                    z.write(root / item, f"{root.name}/{item}")
        else:
            with tarfile.open(archive, "w:gz") as tar:
                tar.add(root, arcname=root.name)
        # Only extract the archive built above.
        unpack = Path(tmp) / "移動 test"
        shutil.unpack_archive(archive, unpack)
        verify(unpack / root.name)
        subprocess.run([unpack / root.name / "bin" / EXE, "doctor"], cwd=unpack, check=True)
    archive.with_name(archive.name + ".sha256").write_text(
        f"{digest(archive)}  {archive.name}\n", encoding="utf-8")
    return archive


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    print(package(parser.parse_args().out))
