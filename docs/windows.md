# Windows source builds

Native Windows x86_64 support is implemented for the Rust crate, Python
binding, and Node.js addon. Experimental Windows x86_64 Python wheels are published on
[PyPI](https://pypi.org/project/iresiphi/) (`uv add iresiphi` or `uv pip install iresiphi`).
The Rust library, Python feature, and Rust test sources have been cross-checked for
`x86_64-pc-windows-gnu` from Linux. This workspace has not run the code on Windows, so
treat native Windows builds as experimental until the test commands below pass on a
Windows machine. The [Wheels workflow](ci.md#wheels-for-every-platform) builds Windows
wheels and runs the Python suite on them. It does not run the Rust or Node checks.

## Build and install from source

Use 64-bit Windows, CPython 3.12 to 3.15, Rust 1.94.0, and the Visual Studio
Build Tools C++ workload. The C++ compiler is needed by bundled native
dependencies.

From PowerShell at the repository root, using [uv](https://docs.astral.sh/uv/):

```powershell
uv venv --python 3.12
.\.venv\Scripts\Activate.ps1
uv pip install -e .
```

Pass `--python 3.13`, `3.14` or `3.15` to select that interpreter (or use
`py -3.12 -m venv .venv` and `python -m pip install -e .` without `uv`). The package is
built locally from the checkout through the pinned `maturin` backend in `pyproject.toml`.

## Run the checks

```powershell
cargo test --locked
python -m unittest discover -s tests -p "python_*.py"
cd bindings/node
npm ci
npm run build
npm test
npm run typecheck
```

The Unix-only filesystem and `/proc` tests are excluded on Windows. The
remaining Rust suite exercises source reads, bundle delivery, cleanup,
and the public Python parity cases. A successful `cargo check` from Linux is
not a substitute for these Windows runs.

Windows source reads reject reparse points in approved paths and verify the
opened file's final path. Staging directories receive an ACL
for the current user. Directory publication
uses a same-volume move that fails if the destination already exists.
