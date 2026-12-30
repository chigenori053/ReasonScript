# Installing on macOS

Use Python 3.11 or newer with Pydantic 2. In the Python environment that
will run the CLI, install it with `python3 -m pip install "pydantic>=2,<3"`.
The standard macOS ZIP uses the existing frontend and the CPU runtime.
GPU acceleration requires a separate GPU-enabled build.

The v0.5.6.9 published prebuilt package is available for Apple Silicon (`arm64`).
Download the ZIP and SHA-256 sidecar from its
[GitHub Release](https://github.com/chigenori053/ReasonScript/releases/tag/v0.5.6.9),
verify them with `shasum -a 256 -c`, then pass the ZIP to
`reason update --package`. For v0.5.6.11 from a clean source checkout, build and
validate a local release-class ZIP before updating:

```sh
python3 scripts/build_update_package.py --version 0.5.6.11 --platform macos --architecture arm64 --format zip --package-class release --expected-commit "$(git rev-parse HEAD)" --out dist
(cd dist && shasum -a 256 -c reasonscript-0.5.6.11-macos-arm64.zip.sha256)
reason update package-validate dist/reasonscript-0.5.6.11-macos-arm64.zip --json
reason update --check --package dist/reasonscript-0.5.6.11-macos-arm64.zip --json
reason update --package dist/reasonscript-0.5.6.11-macos-arm64.zip --json
reason update --validate --json
```

To upgrade from 0.5.6.10, run the update commands with the installed CLI.
For a new installation, unpack the verified ZIP and run
`payload/scripts/install.sh --non-interactive` from the extracted package directory.

Building from source also requires Git and Rust/Cargo. Run `./scripts/install.sh --non-interactive`; then add
`~/.reasonscript/bin` to `PATH`. A custom root can be selected with `--prefix`
or `REASONSCRIPT_HOME`. Prebuilt update packages already contain the native
ReasonRuntime/crates/vision-core and do not require Cargo on the target system.

Verify with `reason doctor --json` and `reason install-validate --json`. Exit code 1 from doctor means a usable but degraded environment, commonly because optional components or PATH registration are absent.
