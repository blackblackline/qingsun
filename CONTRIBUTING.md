# Contributing to Qingsun

English and Chinese reports are welcome. Start with a small reproducible case. Keep all examples synthetic. Please follow the [code of conduct](CODE_OF_CONDUCT.md) and use the [private security process](SECURITY.md) for sensitive reports.

## Windows development environment

Install the Visual Studio C++ desktop build tools, Windows SDK, rustup with the x64 MSVC host and Python 3.11 or newer for UI checks. Open PowerShell in the repository root. Rustup reads `rust-toolchain.toml`. The first build downloads dependencies. If an older native compiler cannot handle a non-ASCII output path, set `$env:CARGO_TARGET_DIR` to a private ASCII-only directory, such as `D:\build\qingsun`, for that shell.

```powershell
cargo run --locked -p apiclient-ui --bin apiclient
```

Use synthetic data in development. The app writes beside its executable. Closing a window and running `cargo clean` can remove that workspace. Use the [packaging guide](packaging/windows/README.md) to test an installed copy separately.

## Before submitting

```powershell
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo xtask check-deps
cargo test --workspace --locked --no-fail-fast
python -B docs/qa/test_theme_contrast.py
python -B packaging/dependencies.py --check
```

On memory-constrained machines set `$env:CARGO_BUILD_JOBS = '1'`. For dependency changes, review the lockfile and run `cargo audit` with the [RustSec tools](https://rustsec.org/). For UI changes, include a small and large window and a light and dark theme. The offscreen renderer needs no real workspace.

```powershell
cargo run --locked -p apiclient-shot -- --demo --state success --theme 1 --out workbench.png
```

Use loopback endpoints for network tests. Cover both the successful operation and the failure that motivated the change. Verify edits after reopening a scratch workspace. For import work, include a request that should remain usable alongside the affected one. For installer changes, exercise both data retention and explicit deletion with the isolated test package.

Describe the user impact, tests and remaining limitations. Submit only changes you have the right to distribute under [GPL-3.0-only](LICENSE). Include attribution and source information for new third-party assets.

## Preparing a private review build

Run `python packaging/source.py target/qingsun-source.zip` from a Git checkout. The script includes current source files, including new implementation files that Git has not tracked yet. It excludes the Git database, personal workspaces, builds and historical review evidence. The destination must be new. Review the file list and scan the extracted tree for sensitive data before sharing. The script does not publish, sign or upload anything.
