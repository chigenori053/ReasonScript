# Installing ReasonScript

## Requirements

Source installation requires Python 3.11 or newer, Pydantic 2, Git, and Rust/Cargo. The
installer is user-scoped and does not require administrator access on macOS or
Linux.

## Platform support

| Platform | Distribution status | Installation path |
| --- | --- | --- |
| macOS Apple Silicon (`arm64`) | v0.5.6.11 local package, v0.5.6.9 published package | Local ZIP, GitHub Release ZIP or source |
| Linux | No official prebuilt package; exercised by repository CI | Source only |
| Windows 11 | No official package; device certification pending | Experimental source installer |

The published v0.5.6.9 macOS arm64 ZIP is attached to the
[v0.5.6.9 GitHub Release](https://github.com/chigenori053/ReasonScript/releases/tag/v0.5.6.9).
Source-install instructions for other
platforms do not imply release-package certification.

## macOS and Linux

```sh
git clone https://github.com/chigenori053/ReasonScript.git
cd ReasonScript
python3 -m pip install "pydantic>=2,<3"
./scripts/install.sh --non-interactive
```

The default binary directory is `~/.reasonscript/bin`. Add it to `PATH` if the
installer asks you to do so. A custom installation root can be selected with
`--prefix` or `REASONSCRIPT_HOME`.

Platform notes: [macOS](macos.md) and [Linux](linux.md).

## Windows 11 (experimental)

From PowerShell:

```powershell
git clone https://github.com/chigenori053/ReasonScript.git
Set-Location ReasonScript
powershell -ExecutionPolicy Bypass -File scripts/install.ps1 -NonInteractive -Json
```

The default root is `%LOCALAPPDATA%\ReasonScript`. Add its `bin` directory to
your user `PATH` if needed. See [Windows notes](windows.md).

## Verify

```sh
reason --version
reason doctor --json
reason install-validate --json
```

`reason doctor` exit code 1 can indicate a usable but degraded setup, such as a
missing optional component or `PATH` entry. Read its structured diagnostics
before reinstalling.

## Maintenance

- [Troubleshooting](troubleshooting.md)
- [Uninstall](uninstall.md)
- `reason update --help` for update-package operations

## Verify the CPU-only inference host

From the repository root, with the development dependencies installed, run

```sh
cargo install --locked --path ReasonRuntime/crates/runtime-cli --root "target/cpu install" --no-default-features
python -m scripts.verify_cpu_runtime "target/cpu install" linux-x86_64
```

Use the native target for the last argument. The CPU runtime portability workflow
checks `linux-x86_64`, `macos-arm64` and `windows-x86_64`. It verifies the actual
host architecture, reasoning and Tensor results, and the `VIS-RUN-001` diagnostic
for unavailable Vision operations. It also tests a separate full source install
and compares its CLI output with the checkout.

The inference host uses UTF-8 JSON over standard input and output. It requires
no GPU, optional SIMD backend or shared memory. Keep this transport available
when evaluating accelerators. Any optional backend must check capabilities
before use. Measure transfer costs before adding shared memory and define
access permissions, ownership, cleanup, synchronization and fallback first.

Use `toolchain.runtime_platform` for host and target naming, executable suffixes
and the default installation root. The installer and updater accept legacy
platform names such as `darwin` and `AMD64`. New source manifests record
canonical names such as `macos` and `x86_64`.

## Distribute inference sources without Geometry or Vision

From a checkout with Python 3.11+ and Cargo, fetch the locked dependencies
and export to a new directory. The export itself works offline.

```sh
cargo fetch --locked --manifest-path ReasonRuntime/Cargo.toml
python -m scripts.export_inference "target/cpu source"
cargo install --locked --offline --path "target/cpu source/crates/runtime-cli" --root "target/cpu install"
python -m scripts.verify_cpu_runtime "target/cpu install" linux-x86_64
```

Use the native target listed in the CPU verification section.
The exported Cargo workspace is relocatable. On another machine, fetch its
locked crates before an offline build. Only Rust and Cargo are needed to
build this host. It accepts the same runtime JSON requests over stdin.
The source package includes the VM, Tensor, native ReasonUnit and reasoning
crates. Its manifests and lock file omit Geometry, Vision and the GPU backend,
including with all features enabled. A Vision instruction returns
`VIS-RUN-001` without invoking MorphoScript. The export excludes the Python
frontend and installer. Keep the full distribution for source compilation,
Cluster, Visualization or embedded Vision support.

Rust users depending directly on `reasonscript-computation-ir` in the full
checkout should enable its `vision` feature when they need the in-process
adapter. The standard `reason-runtime-host` build continues to enable it.
To switch back, use the full host and unset `REASONSCRIPT_RUNTIME_HOST` if
it points to an inference-only installation.


In the full checkout, select features on the runtime CLI package. From
`ReasonRuntime` run `cargo build --release --locked -p reasonscript-computation-runtime-cli`
with one of the following option sets. Use distinct target directories when
keeping multiple hosts.

| Host | Cargo options |
| --- | --- |
| Core CPU | `--no-default-features` |
| Core GPU | `--no-default-features --features gpu` |
| Full CPU | default features |
| Full GPU | `--features gpu` |

The independent CPU export omits both optional backends even under
`--all-features`. See [portable model requests](../guides/model-workloads.md#run-compiled-models-without-python)
for running compiled workloads without the development frontend.
