# Installing ReasonScript

## Requirements

Source installation requires Python 3.11 or newer, Git, and Rust/Cargo. The
installer is user-scoped and does not require administrator access on macOS or
Linux.

## Platform support

| Platform | Distribution status | Installation path |
| --- | --- | --- |
| macOS Apple Silicon (`arm64`) | v0.5.6.9 published package | GitHub Release ZIP or source |
| Linux | No official prebuilt package; exercised by repository CI | Source only |
| Windows 11 | No official package; device certification pending | Experimental source installer |

The latest published macOS arm64 ZIP is attached to the
[v0.5.6.9 GitHub Release](https://github.com/chigenori053/ReasonScript/releases/tag/v0.5.6.9).
Source-install instructions for other
platforms do not imply release-package certification.

## macOS and Linux

```sh
git clone https://github.com/chigenori053/ReasonScript.git
cd ReasonScript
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
