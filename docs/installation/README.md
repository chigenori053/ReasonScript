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
