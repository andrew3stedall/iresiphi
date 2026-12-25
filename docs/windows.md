# Windows source builds

Native Windows x86_64 support is implemented for the Rust crate, Python
binding, and Node.js addon. The Rust library, Python feature, and Rust test
sources have been cross-checked for `x86_64-pc-windows-gnu` from Linux. This
workspace has not run the code on Windows, so treat native Windows builds as
experimental until the test commands below pass on a Windows machine. No Windows
packages are published.

## Build and install

Use 64-bit Windows, CPython 3.12, 3.13 or 3.14, Rust 1.94.0, and the Visual Studio
Build Tools C++ workload. The C++ compiler is needed by bundled native
dependencies.

From PowerShell at the repository root:

```powershell
py -3.12 -m venv .venv
.\.venv\Scripts\Activate.ps1
python -m pip install -e .
```

Use `py -3.13` or `py -3.14` to select that interpreter. The package is built
locally from the checkout through the pinned `maturin` backend in `pyproject.toml`.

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
remaining Rust suite exercises source reads, temporary files, bundle delivery, cleanup,
and the public Python parity cases. A successful `cargo check` from Linux is
not a substitute for these Windows runs.

Windows source reads reject reparse points in approved paths and verify the
opened file's final path. Staging directories and temporary files receive an ACL
for the current user. Temporary files on Windows have a directory entry
while open and are deleted when their handle closes. Directory publication
uses a same-volume move that fails if the destination already exists.
