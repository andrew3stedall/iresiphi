# Local PDF OCR feasibility spike (#459)

> **Research note (January 2027).** Empirical feasibility evaluation for GitHub issue
> [#459](https://github.com/andrew3stedall/iresiphi/issues/459), blocking the local OCR
> implementation tickets ([#460](https://github.com/andrew3stedall/iresiphi/issues/460)–[#464](https://github.com/andrew3stedall/iresiphi/issues/464))
> under [the PDF source specification](../spec/pdf-sources.md) (#444). Companion to the
> [PDF and local OCR technical survey](pdf-ocr-sources.md). No prototype code, product
> dependency changes, or model weights are merged.

## 1. Decision summary

- **Verdict:** **Go for implementation.** Pure-Rust local PDF OCR is feasible within
  Iresiphi's licensing, packaging, memory, and determinism constraints, with three
  explicit release requirements carried into #460 and #461: rotated detection and
  perspective correction on skewed scans, mandatory pre-decode codec preflight, and
  physical cross-CPU reproducibility validation.
- **Chosen OCR runtime:** **`rten = "=0.28.0"`** (`default-features = false`,
  `features = ["onnx_format"]`, `prepack_weights(true)`) + `rten-tensor = "=0.28.0"`.
  It is strictly pure Rust (20 crates, zero `cc`/C/assembly build steps, 100%
  `MIT OR Apache-2.0`), loads ONNX directly in **18.5 ms** (28× faster than `tract`),
  executes dynamic detection and recognition shapes without plan recompilation, and runs
  **1.57× faster** than `tract-onnx = "=0.23.12"` on identical PP-OCRv5 models and
  inputs (**2.81 s** median / **3.67 s** p95 per page single-threaded at 200 DPI,
  **233.8 MiB** peak RSS).
- **Chosen PDF rasterizer:** **`hayro = "=0.10.0"`** paired with the sibling branch's
  `hayro-syntax = "=0.10.0"`, `hayro-interpret = "=0.10.0"`, and `hayro-font = "=0.6.0"`,
  plus direct header preflight via `hayro-jpeg2000 = "=0.6.0"` and `hayro-jbig2 = "=0.5.0"`.
- **Chosen model set (`Apache-2.0`):** Official FP32 **`PP-OCRv5_mobile_det`** +
  **`en_PP-OCRv5_mobile_rec`** ONNX files plus a derived UTF-8 **`en_dict.txt`** (436
  characters; 438 CTC classes including blank and space).
- **Chosen default DPI and detector scaling:** **200 DPI** default (with **300 DPI**
  supported as a binding override) and DBNet **`limit_side_len = 1280`** (critical:
  PaddleOCR's YAML default of `960` downscales invoice small print and caused `7.40%`
  clean CER on the dev split, whereas `1280` cut dev CER to `0.31%`–`0.33%` and reached
  `0.34%` on the held-out clean split).
- **Word-box method (`words` mode under OCR):** Ship OCR `words` mode using **CTC
  timestep alignment refined by vertical ink-projection valleys and vertical margin
  trimming (`ctc_ink`)**, which reached **91.3% recall@IoU 0.50**, **90.7% precision@0.50**,
  **100.0% table column assignment (571/571)**, and **0.56 pt** median horizontal edge
  error on clean held-out invoices (vs 24.7% for proportional splitting and 50.0% for
  untrimmed CTC). Validate skewed-page word geometry in #460 after adding rotated-box
  perspective correction.
- **Cargo feature boundary:** Split `pdf` (lean native-text extraction) and `pdf-ocr`
  (enabling `pdf` plus `hayro` rasterization and `rten`), keeping default and native-PDF
  builds lean.

---

## 2. Environment, commits, and reproducible workspace

- **Inspected repository commits:**
  - `main`: `f84cf706cacb7ab9df04cd847696e07d87ef7f83`
  - `feat/pdf-sources`: `ff0dde0c7d09fd8b6a3d8205124c6f7b231d9feb` (reference for
    `hayro-syntax`/`hayro-interpret = "=0.10.0"`, `hayro-font = "=0.6.0"`, and native
    PDF geometry)
- **Host hardware and toolchain:**
  - CPU: Intel Core i7-8750H @ 2.20 GHz (6 cores / 12 threads, x86_64, SSE4.2, AVX,
    AVX2, FMA, F16C; no AVX-512), scaling governor `powersave`
  - RAM: 15 GiB
  - OS: Linux `7.2.15-4-omarchy` x86_64
  - Rust: `rustc 1.94.0 (4a4ef493e 2026-03-02)`, `cargo 1.94.0 (85eff7c80 2026-01-15)`
    (matching Iresiphi's `rust-version = "1.94"`, edition `2024`)
  - Fixture tools: Python 3.12 (`uv run --no-project` with `reportlab`, `pillow`,
    `numpy`), Ghostscript `10.08.0`, `libtiff` `tiffcp 4.7.2`, OpenJPEG `opj_compress`
- **Preserved outside-repository workspace:** `~/.cache/iresiphi/pdf-ocr-459/` holds the
  isolated audit manifests (`audit/{rten,tract,hayro}`), standalone Rust harness
  (`harness/`), model files (`models/{det,rec}`), fixture generator and generated PDFs
  (`fixtures/`), and raw JSON/text outputs (`results/`).

---

## 3. Runtime, operator, license, MSRV, and pure-Rust audit

### 3.1 Dependency, license, MSRV, and native-code audit

Each stack was resolved in its own locked Cargo manifest and inspected with
`cargo metadata --locked --format-version 1 --filter-platform <target>` across all four
wheel targets (`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`,
`aarch64-apple-darwin`, `x86_64-pc-windows-msvc`). Linux x86_64 was compiled and linked
in `--release` on `rustc 1.94.0`; the other three targets were metadata-audited only
(not cross-compiled on this host).

We define **pure Rust** here as: zero C/C++ runtime libraries, zero `-sys` bindings to
external libraries, and zero build-time `cc` / external assembler compilation of `.c`/`.S`
archives. Rust SIMD intrinsics compiled by `rustc` (`core::arch`) and standard OS CRT
linkage (`libc.so.6`, `libgcc_s.so.1`) are treated as ordinary Rust execution.

| Stack (locked pin & features) | Crates (Linux x64 / ARM64 / macOS / Win) | Declared max MSRV (verified on 1.94.0) | Licenses (all Apache-2.0 compatible?) | `cc` / native build scripts / `.a` archives | Dynamic linkage (`ldd` on Linux x64) |
| --- | --- | --- | --- | --- | --- |
| **`rten = "=0.28.0"`** (`default-features = false`, `features = ["onnx_format"]`) + `rten-tensor = "=0.28.0"` | 20 / 20 / 20 / 19 | `1.94.0` (`rten`, `rten-simd`) — **built cleanly on 1.94.0** | `MIT OR Apache-2.0`, `Apache-2.0 OR MIT` (**Yes**) | **None.** Zero `cc`, zero `.a` archives. (`rayon-core` uses `links = "rayon-core"` purely as Cargo's singleton guard, not a C lib.) | `libc.so.6`, `libgcc_s.so.1` only |
| **`tract-onnx = "=0.23.12"`** (default features) | 113 / 112 / 111 / 112 | `1.91` (`tract-core`) — **built cleanly on 1.94.0** | `MIT`, `Apache-2.0`, `BSD-2-Clause`, `Zlib`, `Unlicense`, `BlueOak-1.0.0`, `Unicode-3.0` (**Yes**) | **`cc = 1.16.0` on all 4 targets.** `tract-linalg/build.rs` runs the host C/ASM toolchain to assemble and statically link 6 `.a` archives on Linux x64 (`libx86_64.a` 171 KiB, plus AVX-512/VNNI/BF16/AMX archives totaling 309 KiB). | `libc.so.6`, `libgcc_s.so.1` only (statically linked `.a` asm) |
| **`hayro = "=0.10.0"`**, `hayro-interpret = "=0.10.0"`, `hayro-syntax = "=0.10.0"`, `hayro-font = "=0.6.0"` | 80 / 80 / 80 / 80 | `1.92` (`hayro`) — **built cleanly on 1.94.0** | `Apache-2.0`, `MIT`, `BSD-3-Clause`, `Zlib`, `0BSD`, `Unlicense`, `Unicode-3.0` (**Yes**) | **None.** Zero `cc`, zero `-sys`, zero `links`, zero `.a` archives (`hayro` uses `#![forbid(unsafe_code)]`; `hayro-syntax` enables pure-Rust `hayro-ccitt 0.6.0`, `hayro-jbig2 0.5.0`, `hayro-jpeg2000 0.6.0`, `zune-jpeg 0.5`). | `libc.so.6`, `libgcc_s.so.1` only |

Key packaging takeaway: `tract-onnx` links no external shared runtime libraries at run
time, but its `tract-linalg` build script requires a working native assembler/C compiler
(`cc`, plus MASM/Clang probes on Windows/ARM64) across all four wheel targets and took
2m10s to build in release vs ~15s for `rten`. `rten` satisfies the specification's
literal pure-Rust dependency boundary with 5.6× fewer crates. Its MSRV (`1.94.0`) sits
right at Iresiphi's `1.94` floor, so future `rten` bumps must be pinned carefully.

### 3.2 ONNX operator and dynamic-shape compatibility

Inspected graphs:
- **`PP-OCRv5_mobile_det`** (`inference.onnx`, 4.7 MiB): ONNX IR v6, opset 11, 526 nodes,
  12 unique ops (`Add`, `BatchNormalization`, `Concat`, `Conv`, `ConvTranspose`,
  `GlobalAveragePool`, `HardSigmoid`, `Identity`, `Mul`, `Relu`, `Resize`, `Sigmoid`),
  input `x: f32[B, 3, H, W]`, output `fetch_name_0: f32[B, 1, H, W]` (post-`Sigmoid`
  probabilities).
- **`en_PP-OCRv5_mobile_rec`** (`inference.onnx`, 7.5 MiB): ONNX IR v3, opset 7, 1,019
  nodes, 25 unique ops (`Add`, `AveragePool`, `BatchNormalization`, `Concat`, `Constant`,
  `Conv`, `Div`, `GlobalAveragePool`, `HardSigmoid`, `Identity`, `MatMul`, `Mul`, `Pow`,
  `ReduceMean`, `Relu`, `Reshape`, `Shape`, `Sigmoid`, `Slice`, `Softmax`, `Sqrt`,
  `Squeeze`, `Sub`, `Transpose`, `Unsqueeze`), input `x: f32[B, 3, 48, W]`, output
  `fetch_name_0: f32[B, T, 438]` (post-`Softmax` probabilities).

Probe results across detector shapes (`640×480`, `960×736`, `1280×992`) and recognizer
widths (`160`, `320`, `640`, `1280`):
- **`rten 0.28.0`:** Loaded both `.onnx` files directly via `Model::load_file` with no
  `.rten` conversion and executed every dynamic `(H, W)` and `W` shape out of the box.
- **`tract-onnx 0.23.12`:**
  - `rec` optimized symbolically (`rec_dyn = true`) and ran dynamic widths cleanly.
  - `det` **failed symbolic optimization** at FPN `node #747 "Concat.0"`: `tract` could
    not unify symbolic expressions `8 * ceil(H/32)` and `4 * max(2*ceil(H/32), ceil(H/16))`.
    Overriding the input fact also failed until `.with_ignore_value_info(true)` was set
    on `tract_onnx::onnx()`. With `.with_ignore_value_info(true)` plus concrete per-shape
    plan compilation and caching (`(H, W)` multiples of 32), `tract` ran every shape.
- **Numerical agreement between `rten` and `tract` on identical inputs:**
  - Detector: `max_abs_diff = 2.12e-7` to `4.43e-7` (`mean_abs_diff = 4.06e-8`).
  - Recognizer: `max_abs_diff = 1.37e-6` to `3.49e-6` (`mean_abs_diff = 2.62e-9` to
    `4.63e-9`).

---

## 4. Models, provenance, and binding file contract

Both models come from first-party PaddlePaddle Hugging Face repositories whose model
cards declare **`Apache-2.0`**. No model files are committed to git or bundled into
packages.

| Role | Upstream source & pinned commit | File | Size | Verified SHA-256 |
| --- | --- | --- | --- | --- |
| Detector | [`PaddlePaddle/PP-OCRv5_mobile_det_onnx`](https://huggingface.co/PaddlePaddle/PP-OCRv5_mobile_det_onnx/tree/e6f4fa85f00e168c862bc462aebca69eef9b3d3d) @ `e6f4fa85f00e168c862bc462aebca69eef9b3d3d` | `inference.onnx` | 4.7 MiB | `a431985659dc921974177a95adcfbb90fd9e51989a5e04d70d0b75f597b6e61d` |
| Detector config (provenance/reference) | Same revision | `inference.yml` | 903 B | `98069072e1b6b37d727fd9d9f11725faa46d6ea0de012f2ed26caea011c37699` |
| Recognizer | [`PaddlePaddle/en_PP-OCRv5_mobile_rec_onnx`](https://huggingface.co/PaddlePaddle/en_PP-OCRv5_mobile_rec_onnx/tree/3fafbc3b5dcf93dd72add9f48368be8a3a2cd33b) @ `3fafbc3b5dcf93dd72add9f48368be8a3a2cd33b` | `inference.onnx` | 7.5 MiB | `b5f833dfc5d0eb71da397b4efa06ebeee9b431b690a47d6af40d77d8eabc557f` |
| Recognizer config (source of dict) | Same revision | `inference.yml` | 3.9 KiB | `27e91d0582f40168aa218303c76e184bc78fa7a5d105aad0cfbad8458b441067` |
| Derived dictionary | Extracted from `PostProcess.character_dict` in `en_PP-OCRv5_mobile_rec_onnx/inference.yml` (UTF-8, `\n`-separated, 436 lines) | `en_dict.txt` | 1.3 KiB | `e025a66d31f327ba0c232e03f407ae8d105e1e709e7ccb3f408aa778c24e70d6` |

### Dictionary & preprocessing verification
- `en_dict.txt` has **436** symbols (ASCII digits, letters, punctuation, `€`, `£`, `¥`,
  `±`, `×`, accented Latin, Greek). `en_PP-OCRv5_mobile_rec` outputs **438** classes:
  index `0` = CTC blank, indices `1..=436` = `en_dict.txt` lines in order, index `437`
  = `' '` (space).
- Detector preprocessing (`inference.yml`): BGR channel order, `scale = 1/255`,
  `mean = [0.485, 0.456, 0.406]`, `std = [0.229, 0.224, 0.225]`, rounded to multiples of
  32; DB postprocess `thresh = 0.3`, `box_thresh = 0.6`, `unclip_ratio = 1.5`.
- Recognizer preprocessing: height `48`, preserve aspect ratio, BGR order, normalize
  `(pixel / 255.0 - 0.5) / 0.5`, right-padded with `0.0` to a multiple of 32 (minimum
  width `96`, maximum `3200`).
- **Orientation classifier omitted from default profile:** PDF `/Rotate` is normalized by
  `hayro::render`. Upside-down image scans are out of the initial three-file profile and
  can be added as an optional fourth model file later if needed.

### Binding file contract (for users and #460)
A PDF binding using local OCR names **three explicit local files** (all admitted under
`Policy::allowed_read_roots`, never downloaded at runtime, and SHA-256 hashed into the
run manifest):
1. `det_model`: path to `PP-OCRv5_mobile_det` `inference.onnx`
2. `rec_model`: path to `en_PP-OCRv5_mobile_rec` `inference.onnx`
3. `rec_dict`: path to UTF-8 newline-delimited `en_dict.txt` (or, if #460 accepts
   `inference.yml` directly, `rec_config` must be admitted and hashed identically)

Users download `inference.onnx` and `inference.yml` from the pinned Hugging Face
revisions above (verifying the SHA-256 hashes) and extract `en_dict.txt` from
`PostProcess.character_dict` (documented in
[#465](https://github.com/andrew3stedall/iresiphi/issues/465)).

---

## 5. Synthetic test corpus

All test pages are 100% synthetic or openly licensed:
- **Invoices (4 development + 8 held-out = 12 pages):** Generated by seeded ReportLab
  scripts using system Liberation fonts (`LiberationSans`, `LiberationSerif`,
  `LiberationMono`, SIL OFL 1.1). Ground-truth word text, advance-width top-left boxes,
  line IDs, column X-ranges, and labeled critical fields (`invoice_no`, `invoice_date`,
  `po_no`, `tax_id`, `subtotal`, `tax`, `total`, and per-row SKU/Qty/Unit/Amount) are
  emitted by the layout engine independently of OCR. Digital PDFs are rasterized once
  with Ghostscript at 300 DPI into scan masters, wrapped into image-only PDFs, and then
  rendered by `hayro` at 150, 200, and 300 DPI.
  - **Dev (`dev_01`–`dev_04`):** Letter ruled, A4 borderless serif, Letter 7.2–8.0 pt
    small print (`€`), A4 word-box stress (`111.11` vs `WWW.MM`, multi-space gaps, `£`).
  - **Held-out clean (`test_01`–`test_05`, 974 words, 6,534 chars, 292 critical fields):**
    sparse ruled Letter, dense 16-row wrapped A4, borderless serif Letter, monospaced
    word-box stress A4 (`€`), dense 18-row 7.2–7.8 pt small print Letter (`£`).
  - **Held-out degraded (`test_06`–`test_08`, 522 words, 3,537 full-page joined chars /
    3,298 per-line chars excluding inter-line separators, 157 critical fields):**
    deterministic skew (`+1.2°`, `-1.0°`, `+0.8°`), Gaussian blur (`σ = 0.4–0.5`),
    additive noise (`σ = 4–6`), contrast reduction (`0.85–0.90`), JPEG Q70–75, with
    ground-truth polygons transformed by the same affine skew matrix. `test_08` additionally
    stores a sideways landscape scan restored upright by `/Rotate 90` and `/CropBox [36 36 756 576]`.
- **Multi-page memory batches:** `batch_10p_distinct.pdf`, `batch_20p_distinct.pdf`
  (distinct JPEG per page), and `batch_20p_shared.pdf` (shared XObject across 20 pages).
- **Codec & API corpus:** CCITT Group 4 (`tiffcp -c g4`), JPEG RGB/Gray, JPEG2000
  (`opj_compress`), openly licensed JBIG2 streams (`generic_template0.jbig2` ->
  `truchet.png`, `symbol_global.jbig2` -> `honeycomb.png`, `memory_page.jbig2`) from
  [`LaurenzV/hayro`](https://github.com/LaurenzV/hayro/tree/be5e941fe38fb23d161d47e24f36c6a1401bf64b/hayro-jbig2/tests)
  at commit `be5e941fe38fb23d161d47e24f36c6a1401bf64b` (`Apache-2.0 OR MIT`), plus
  adversarial truncated/oversized/contradictory PDFs and `api_{tr,unicode,images}.pdf`.

---

## 6. Measurements: startup, latency, memory, and accuracy

### 6.1 Dev-set calibration (frozen before scoring held-out pages)

Sweeping `dev_01`–`dev_04` on `rten` (single core pinned) revealed two decisive tuning
facts:

| Config (`rten`, 1 thread, `dev_01`–`dev_04`) | Clean CER (5,083 chars) | Fields exact (229) | `ctc_ink` Word R@50 (756) | Per-page wall (range) | Peak RSS |
| --- | --- | --- | --- | --- | --- |
| 200 DPI, `limit_side_len=960`, `rec_min_w=320`, `prepack=false` | **7.40%** (376 errs) | 216/229 | 49.3% | 3.44–4.67 s | 156.9 MiB |
| 300 DPI, `limit_side_len=960`, `rec_min_w=96`, `prepack=true` | **7.38%** (375 errs) | 213/229 | 56.1% | 2.44–3.29 s | 204.7 MiB |
| 200 DPI, `limit_side_len=1280`, `rec_min_w=320`, `prepack=false` | **0.31%** (16 errs) | 219/229 | 79.6% (pre-vtrim) | 3.76–5.29 s | 232.8 MiB |
| 200 DPI, `limit_side_len=1280`, `rec_min_w=96`, `prepack=true` (+ vtrim) | **0.33%** (17 errs) | 217/229 | **94.6%** | **2.86–3.68 s** | **233.7 MiB** |
| 300 DPI, `limit_side_len=1536`, `rec_min_w=96`, `prepack=true` (pre-vtrim) | **0.30%** (15 errs) | 215/229 | 89.4% (pre-vtrim) | 3.29–4.37 s | 334.1 MiB |

1. **Detector downscaling (`960` vs `1280`):** Keeping PaddleOCR's default `960` erases
   the benefit of 300 DPI and misses 7–8 pt invoice lines (`7.4%` CER). Raising
   `limit_side_len` to `1280` cut CER **22×** (`0.33%`).
2. **Recognizer min-width and prepacking:** Lowering right-padding min-width from `320`
   to `96` (multiple of 32) and enabling `rten`'s `prepack_weights(true)` cut 4-page dev
   wall time by **28.4%** (`17.23 s -> 12.34 s`; `23.9%`–`30.4%` per page) with no
   accuracy loss. All held-out runs froze `limit_side_len = 1280` and `rec_min_w = 96`.

### 6.2 Startup and model load (5 fresh processes, pinned CPU 0)

| Runtime | SHA-256 admission (3 files) | Model load (`det` + `rec`) | First `det` (960×736) | First `rec` (48×320) | Peak RSS after load | OS threads (`RTEN_NUM_THREADS=1`) |
| --- | --- | --- | --- | --- | --- | --- |
| `rten 0.28.0` (`prepack=false`) | 56.7 ms | **18.1 ms** | 366.1 ms | 33.4 ms | 28.3 MiB | 3 (8 without env var) |
| `rten 0.28.0` (`prepack=true`) | 53.4 ms | **18.5 ms** | 360.6 ms | 32.5 ms | 29.4 MiB | 3 (8 without env var) |
| `tract-onnx 0.23.12` | 54.6 ms | 512.4 ms | 495.0 ms (incl. concrete plan compile) | 59.4 ms | 49.2 MiB | 1 |

*Threading finding:* Without `RTEN_NUM_THREADS=1`, `rten::Model::load_file` initializes
RTen's global physical-core Rayon pool (6 threads on this host) during graph optimization,
yielding **8 OS threads** even when `RunOptions` passes a 1-thread `ThreadPool`. Setting
`RTEN_NUM_THREADS=1` (or avoiding global pool init) reduces OS threads to **3** (main +
1 global pool thread + 1 `RunOptions` pool thread; or 2 if reusing `rten::thread_pool()`).

### 6.3 Held-out single-threaded latency, peak RSS, and accuracy

Measured across **5 fresh-process repetitions** of all 8 held-out pages (`40` page runs
per cell), alternating `rten` and `tract`, pinned to CPU 0 (`cpu/wall = 0.99`), after a
2-page warmup (`dev_01`, `dev_02`):

| Engine & DPI | Render px (Letter) -> Det in px | Median / p95 / max wall per page | Stage medians (render / det / rec / pre+post) | Inference-only 8p sum (vs end-to-end 8p median) | Peak RSS (median) | Clean CER (6,534 chars) | Clean fields (292) | Degraded fields (157) | Degraded matched-line CER* (3,298 chars) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `rten` @ 150 DPI (1 rep) | `1275×1649` -> `992×1280` | 2.72 s / 3.64 s / 3.64 s | 42 / 629 / 1,920 / 88 ms | 22.29 s (vs 22.66 s) | 229.3 MiB | **0.26%** (17) | 276/292 (94.5%) | 149/157 (94.9%) | 26.86% (886/3,298) |
| **`rten` @ 200 DPI** | `1699×2200` -> `992×1280` | **2.81 s / 3.67 s / 3.69 s** | 53 / 628 / 2,010 / 90 ms | 22.58 s (vs 23.08 s) | **233.8 MiB** | **0.34%** (22) | 274/292 (93.8%) | 148/157 (94.3%) | 25.05% (826/3,298) |
| `tract` @ 200 DPI | `1699×2200` -> `992×1280` | 4.42 s / 5.89 s / 5.91 s | 45 / 622 / 3,561 / 91 ms | 35.82 s (vs 36.28 s) | 206.6 MiB | **0.34%** (22) | 274/292 (93.8%) | 148/157 (94.3%) | 25.05% (826/3,298) |
| `rten` @ 300 DPI | `2550×3299` -> `992×1280` | 3.17 s / 3.77 s / 3.79 s | 93 / 627 / 2,317 / 96 ms | 22.88 s (vs 23.71 s) | 261.1 MiB | **0.37%** (24) | 273/292 (93.5%) | **150/157 (95.5%)** | 26.65% (879/3,298) |
| `tract` @ 300 DPI | `2550×3299` -> `992×1280` | 4.52 s / 6.02 s / 6.06 s | 93 / 629 / 3,601 / 91 ms | 36.50 s (vs 37.17 s) | 251.8 MiB | **0.37%** (24) | 273/292 (93.5%) | **150/157 (95.5%)** | 26.65% (879/3,298) |

\* **Diagnosed accuracy details (must not be hidden by aggregates):**
1. **Why `rten` and `tract` are identical in accuracy but 1.57× apart in speed:** Both run
   the exact same DBNet (`~625 ms`), while `rten`'s SVTR/CTC recognition is **1.77× faster**
   (`2.01 s` vs `3.56 s`), dominating page time (~70% of wall time).
2. **Clean field errors (`18/292` misses at 200 DPI):** Every non-monospaced numeric amount,
   date, quantity, subtotal, tax, and total matched **100%**. The 18 misses consisted of:
   - **12 deliberate visual-confusable SKU/ID errors** (`SKU-10I0B -> SKU-1010B`,
     `VAL-204O9 -> VAL-20409`, `FLT-44I2K -> FLT-4412K`, `INV-I10O-9090 -> INV-I100-9090`)
   - **5 monospaced comma-spacing errors** on `test_04` (`LiberationMono`: `€1,200.00 -> €1, 200.00`),
     important for #464's raw-text diagnostic preservation
   - **1 CTC repeated-wide-glyph collapse** on `test_04` (`WWW.MM -> WW.MM`)
3. **Why degraded CER was high (`25%` matched-line, `40.7%` naive full-page reading-order)
   while degraded fields stayed `94.3–95.5%` exact:** The throwaway harness used
   axis-aligned DBNet bounding boxes (`min_x..max_x, min_y..max_y`) instead of oriented
   `minAreaRect` polygons + perspective warp. On `±1.0°–1.2°` skewed pages (`test_06`–`test_08`),
   an axis-aligned box around a 450 pt wide line includes ~50% empty white triangles,
   pulling mean probability below `box_thresh = 0.6` and dropping 2–7 long description/footer
   lines per page, while short invoice cells (SKUs, quantities, amounts, totals) still
   scored `148–150 / 157` (the only 7–9 misses were the same `I/1` & `O/0` SKUs).
   **Action for #460:** Implement rotated `minAreaRect` polygon scoring and 4-corner
   perspective crop warp (matching upstream `DBPostProcess`) and verify degraded skewed
   CER drops below 5%.

### 6.4 Multi-page and multi-worker memory scaling

Dropping each page's `Pixmap` immediately after OCR yields **flat memory** across 1, 10,
and 20 pages:

| Run (200 DPI unless noted) | Init HWM | After page 1 (HWM / live RSS) | After page 10 (HWM / live RSS) | After page 20 (HWM / live RSS) | OS threads |
| --- | --- | --- | --- | --- | --- |
| `hayro` render-only, `batch_20p_distinct` (200 DPI) | 19.4 MiB | 56.4 / 50.8 MiB | 61.5 / 61.5 MiB | 65.0 / 65.0 MiB | 1 |
| `hayro` render-only, `batch_20p_distinct` (300 DPI) | 19.5 MiB | 86.6 / 46.2 MiB | 110.7 / 22.5 MiB | 110.7 / 22.5 MiB | 1 |
| `hayro` render-only, `batch_20p_shared` (200 DPI) | 9.7 MiB | 46.9 / 41.2 MiB | 51.7 / 51.7 MiB | 51.7 / 51.7 MiB | 1 |
| `rten` full OCR, `batch_20p_distinct` | 39.2 MiB | 242.1 / 140.6 MiB | 242.3 / 103.2 MiB | **242.3 / 103.2 MiB** | 3 |
| `rten` full OCR, `batch_20p_shared` | 29.4 MiB | 232.4 / 130.9 MiB | 232.7 / 93.5 MiB | **232.7 / 93.5 MiB** | 3 |
| `tract` full OCR, `batch_20p_distinct` | 60.0 MiB | 201.2 / 112.7 MiB | 216.1 / 117.9 MiB | **216.1 / 113.6 MiB** | 1 |

**Multi-worker concurrency (`rten`, 4 pages `test_01`–`test_04`, 200 DPI, sharing one `Arc<Model>`):**
- **1 worker (inline on main thread):** `12.49 s` wall, `236.0 MiB` peak RSS, `3` OS
  threads (main + 1 global pool + 1 worker pool), `cpu/wall = 1.00`.
- **4 concurrent spawned workers** (each with its own `ThreadPool::with_num_threads(1)`):
  **`5.44 s` wall (2.30× speedup -> 1.36 s/page effective)**, **`834.5 MiB` peak RSS**
  (**~200 MiB incremental peak RSS per concurrent worker**, driven by concurrent DBNet
  `1280×992` activations), **`10` OS threads** (`2W + 2` for `W >= 2` spawned workers
  with `RTEN_NUM_THREADS=1`: main + global pool + `W` outer workers + `W` 1-thread RTen
  pools), `cpu/wall = 3.52 <= 4.0`, and **100% bit-for-bit identical canonical hashes**
  on all 4 pages.

---

## 7. Word-box derivation comparison

Evaluated 1-to-1 against independently generated ground-truth word polygons (exact text
AND `IoU >= 0.50` / `>= 0.75`) on the held-out corpus:

| Method (`rten`, 200 DPI) | Subset | Precision @0.50 | Recall @0.50 (matched / GT) | Recall @0.75 | Column assignment | Median horiz. edge err |
| --- | --- | --- | --- | --- | --- | --- |
| Proportional char split | Clean (`test_01`–`05`) | 24.6% | 24.7% (241/974) | 0.2% | 100.0% (116/116) | 2.49 pt |
| Raw CTC timestep (`return_word_box`) | Clean (`test_01`–`05`) | 49.7% | 50.0% (487/974) | 0.2% | 100.0% (269/269) | 1.24 pt |
| **`ctc_ink` (CTC + ink valley + vtrim)** | **Clean (`test_01`–`05`)** | **90.7%** | **91.3% (889/974)** | **53.5%** | **100.0% (571/571)** | **0.56 pt** |
| `ctc_ink` @ 300 DPI | Clean (`test_01`–`05`) | 91.5% | 92.1% (897/974) | 52.5% | 100.0% (584/584) | 0.54 pt |
| `ctc_ink` @ 150 DPI | Clean (`test_01`–`05`) | 90.5% | 90.9% (885/974) | 49.7% | 100.0% (566/566) | 0.51 pt |
| `ctc_ink` @ 200 DPI | Degraded (`test_06`–`08`) | 92.1% | 69.5%* (363/522) | 31.8% | 100.0% (170/170) | 0.66 pt |

\* On degraded pages, recall reflects the dropped skewed long lines from axis-aligned DBNet
postprocessing; among detected words, precision@0.50 stayed **92.1%** and column
assignment stayed **100.0% (170/170)**.

**Why `ctc_ink` beat raw CTC by +41 percentage points:**
1. DBNet expands crops by `unclip_ratio = 1.5` to give the recognizer margin, making raw
   line boxes ~40–60% taller than font ascent/descent and capping raw CTC IoU around
   0.50–0.65. Trimming top/bottom white margins in the 48 px crop (retaining ~12%/15%
   ascent/descent padding) restores tight word height without disturbing recognition.
2. Snapping CTC inter-word boundaries to the widest whitespace valley in the 48 px crop's
   vertical ink projection cuts median horizontal edge error from `1.24 pt` to `0.56 pt`
   (and p95 to `~1.0 pt`), handling proportional fonts (`111.11` vs `WWW.MM`) and wide
   multi-space gaps accurately.

**Recommendation:** Ship OCR `words` mode using `ctc_ink`. Document approximate box
agreement vs native PDF text (typically `<= 1.5 pt` horizontally, `<= 3.0 pt` vertically
on clean scans), and require #460 to inverse-warp `ctc_ink` word boxes through the
perspective transform and validate skewed-scan geometry. If a future workload cannot meet
word-box accuracy on severely degraded scans, fall back to `lines`/`blocks` mode rather
than silently substituting proportional guesses.

---

## 8. Determinism and reproducibility

Tested on 4 held-out pages (`test_01`, `test_03`, `test_06`, `test_08`) at 200 DPI with
the spec's quantization rules (visual PDF points to 2 decimal places, page-normalized
`[0, 1]` to 6 decimal places, confidence to 4 decimal places; half-away-from-zero rounding):

| Comparison | Raw FP32 tensors identical? | Max raw conf delta | Max raw box delta | Canonical quantized identical? |
| --- | --- | --- | --- | --- |
| `rten`: 5 fresh processes & 5 in-process repeats | **Yes** | `0` | `0` | **Yes** |
| `rten`: intra-op threads 1 vs 2 vs 4 | **Yes** | `0` | `0` | **Yes** |
| `rten`: outer page workers 1 vs 4 (ordered; both shared engine and 4 independent 1-thread pools in `par-workers`) | **Yes** | `0` | `0` | **Yes** |
| `tract`: 5 fresh procs, 5 repeats, intra 1/2/4, outer 1 vs 4 (ordered) | **Yes** | `0` | `0` | **Yes** |
| `tract` kernel-path check on one CPU (`TRACT_CPU_ISA`: native AVX2+FMA vs `-fma`, `-avx2,-fma`, `-avx,-avx2,-fma,-f16c`)* | **No** | `3.76e-6` | `0.00 pt` | **Yes** (`0` diffs on 4 pages) |
| `rten` vs `tract` (same AVX2+FMA CPU) | **No** | `1.09e-5` | `0.00 pt` | **No** — **1 quantized diff**: `test_03` `'150'` conf `0.777153` (`0.7772`) vs `0.777149` (`0.7771`) |

\* *Scope limitation:* This host has AVX2/FMA and no `qemu-x86_64` installed; `rten 0.28.0`
exposes no supported runtime ISA switch. The `TRACT_CPU_ISA` results above are
**kernel-path evidence on one x86_64 CPU**, not physical cross-CPU proof. Cross-CPU
testing of `rten` (e.g. x86_64 AVX2 vs Linux/macOS ARM64 NEON and non-AVX2 x86_64) is an
explicit follow-up validation target for #461 / cross-platform CI.

**What reproducibility Iresiphi can truthfully promise:**
1. **Exact bit-for-bit reproducibility** (text, confidence, boxes, reading order, and first
   error) for a **fixed runtime version, model SHA-256 set, build, and CPU execution
   path**, across repeated runs and any supported worker count.
2. **Not exact across ISAs/CPUs even after quantization:** The `rten` vs `tract` diff on
   `test_03` `'150'` (`0.777149` vs `0.777153` crossing `0.77715`) proves empirically
   that `~1e-5` FP32 drift can flip a quantized 4-decimal confidence digit (or a boundary
   near DBNet `thresh`/`box_thresh` or `min_confidence`). Treat bounded cross-ISA drift
   as a validation target until physical cross-CPU testing establishes defensible
   tolerances.

---

## 9. Hayro rasterization bounds and interpreter API audit

### 9.1 Codec rasterization and bounded-memory verification (`hayro 0.10.0`)

All four required scan codecs decoded cleanly through `hayro::render` (`vello_cpu` forced
to `num_threads: 0` inside `hayro::derive_settings`):

| Fixture | Codec | Render dims | Render time | Verification |
| --- | --- | --- | --- | --- |
| `codec_ccitt_g4.pdf` | `/CCITTFaxDecode` (Group 4) | `1699×2200` | 47.0 ms | OCR found all 54 lines, exact invoice no & supplier |
| `codec_jbig2_generic.pdf` | `/JBIG2Decode` (generic) | `163×109` | 0.3 ms | **100.0% exact pixel match** vs `truchet.png` (0 diff px) |
| `codec_jbig2_globals.pdf` | `/JBIG2Decode` (`/JBIG2Globals`) | `163×109` | 0.2 ms | **100.0% exact pixel match** vs `honeycomb.png` (0 diff px) |
| `codec_jpeg_rgb.pdf` / `gray` | `/DCTDecode` (RGB / Gray) | `1699×2200` | 48.8 / 29.4 ms | OCR found all 54 lines, exact invoice no & supplier |
| `codec_jpx.pdf` | `/JPXDecode` (JPEG2000) | `1699×2200` | 328.6 ms | OCR found all 54 lines, exact invoice no & supplier |
| Cropped `hayro::render_into` (#463) | `test_01` `[40,40,570,140]` pt | `1473×278` | 41.5 ms | Allocated **1.56 MiB** RGBA (vs 14.26 MiB full page); extracted all 16 header lines |

**Source audit and adversarial bounded-memory probes (isolated child processes, 64 MiB decoded-image budget):**

| Adversarial PDF | Without caller preflight | With caller preflight | Source-level root cause & required guard |
| --- | --- | --- | --- |
| `adv_ccitt_bomb_16k.pdf` (4.8 KiB, `16384×16384` 1-bit CCITT) | Decoded to 8 bpc; **271.2 MiB RSS** (241 ms) | **Rejected in 0.94 ms, 9.4 MiB RSS** | `hayro-syntax/src/filter/ccitt.rs` allocates `columns * rows` with no internal cap (and grows dynamically if `rows == 0`). **Preflight:** check XObject `/Width`, `/Height`, and `/DecodeParms /Columns`/`/Rows`, rejecting `rows == 0` or `cols * rows > budget`. |
| `adv_jpx_contradictory_4k.pdf` (1.1 KiB, PDF dict `16×16` wrapping `4000×4000` JP2) | Ignored dict dims; **379.8 MiB RSS** (459 ms) | **Rejected in 0.25 ms, 9.7 MiB RSS** | `hayro-syntax/src/filter/jpx.rs` uses the JPX codestream dimensions, not the PDF dict, and has no memory cap (DWT working set is ~6× RGB). **Preflight:** call header-only `hayro_jpeg2000::Image::new` to verify dimensions and reject contradictions/over-budget before rendering. |
| `adv_jbig2_memory_page.pdf` (PDF dict `64×64`, JBIG2 header `1024×1024`) | Decoded `1024×1024`; 36.6 MiB RSS | Caught `1024×1024` vs `64×64` contradiction | `hayro-jbig2` has `DecodeSettings::memory_limit`, **but `hayro-syntax/src/filter/jbig2.rs` hard-codes `DecodeSettings::default()` = 1 GiB (`1 << 30`)**. **Preflight:** call `hayro_jbig2::Page::new_embedded` with Iresiphi's tight `memory_limit` to check page header dimensions & budget before rendering (and track upstream `DecodeSettings` plumbing if tighter internal bounds are needed). |
| `adv_huge_page_u16.pdf` (`/MediaBox [0 0 20000 20000]`) | Caller checked `pdf_render_bytes` (11.50 GiB / 12,345,876,544 B) -> rejected in **0.08 ms, 9.4 MiB RSS** | Same | `hayro::render` casts `(width * x_scale) as u16`, which silently saturates at `65535` on oversized pages. **Preflight:** compute dimensions and `w * h * 4` in checked `usize`/`u64`, rejecting `> u16::MAX` or `> pdf_render_bytes` before calling `hayro::render_into`. |
| Truncated CCITT, JBIG2, JPEG, JPX payloads | All exited cleanly without panic (1.5–285 ms; JPX peak 205 MiB for 2550×3300) | Same | `hayro-syntax` decodes leniently on truncation (partial/blank output). |

**Bottom line on bounds:** `hayro` does **not** enforce tight per-image decode budgets
internally (only `hayro-jbig2`'s fixed 1 GiB cap and `dct.rs`'s `u16` SOF patch). Safe
in-process bounded decoding requires **mandatory caller-side preflight** over all page
Image XObjects (and inline images) plus checked `pdf_render_bytes` before calling
`hayro::render_into`.

### 9.2 `hayro-interpret 0.10.0` API audit (`api_{tr,unicode,images}.pdf`)

| Question | Observed `hayro-interpret 0.10.0` behavior | Gap & concrete workaround |
| --- | --- | --- |
| **Invisible text (`3 Tr`)** | `api_tr.pdf`: `0 Tr` -> `DrawMode::Fill`; `3 Tr` (top-level and inside nested Form XObject) -> `DrawMode::Invisible` with full Unicode & geometry; **`7 Tr` (clip-only) ALSO -> `DrawMode::Invisible`** (followed immediately by `push_clip_path`). | **Gap:** `DrawMode::Invisible` conflates `3 Tr` and `7 Tr`. **Workaround:** in #462, track `Tr` state in a bounded syntax pass (following Form XObjects and `q`/`Q`, reusing `feat/pdf-sources`'s content walker) or correlate `DrawMode::Invisible` with whether a text clip path is pushed; optionally request a typed `Tr` / `clip` flag upstream in `hayro-interpret`. |
| **Missing / broken Unicode mappings** | `api_unicode.pdf`: (1) healthy `/ToUnicode` -> `"INV1"`, `unmapped=0`; (2) absent `/ToUnicode` + WinAnsi -> `"INV1"`, `unmapped=0`; (3) absent `/ToUnicode` + unmapped custom glyph names -> `as_unicode() == None` (`3/3` unmapped); (4) corrupt `/ToUnicode` (`U+FFFD`, PUA `U+E001`, ctrl `U+0007`) -> `3/3` flagged via codepoint check; (5) well-formed-but-wrong `/ToUnicode` (Caesar shift) -> `"XYZ9"`, `0` unmapped, `0` bad codepoints. Note: `Device::begin_marked_content` IS exposed for `/ActualText`. | **Gap:** `as_unicode()` does not distinguish `/ToUnicode` from encoding fallback, and cannot detect plausible-but-wrong CMaps. **Workaround:** combine `hayro-syntax` font-dictionary `/ToUnicode` presence (already in `feat/pdf-sources:fonts.rs`) with `as_unicode() == None` + `U+FFFD`/PUA/control ratios for `ocr: "auto"`, and document `ocr: "always"` as the required override for cipher-shifted CMaps. |
| **Image placement & coverage** | `api_images.pdf`: `Device::draw_image(image, props)` reported exact coordinates for all 7 image kinds without decoding pixels — logo (`0.33%` area), embedded scan (`24.76%`), **`W n`-clipped 400×400 image correctly reduced to `0.19%`** via `push_clip_path`/`pop_clip`, 45° rotated image, Form XObject image, inline image (`BI/ID/EI`), and `Image::Stencil` mask — plus exact rotated top-left `/CropBox` coordinates on `/Rotate 90`. | **Gap:** On Page 3 (`/UserUnit 2.0`), `page.render_dimensions()` returned `612×792` (unscaled user units), NOT `1224×1584`. Native glyphs and `hayro::render` remain mutually aligned in `render_dimensions()` space, **but** DPI-to-physical-inch scaling must read `/UserUnit` from the page dict if present. |

---

## 10. Required updates to specification and OCR tickets

- **[`docs/spec/pdf-sources.md`](../spec/pdf-sources.md) (#444):**
  - Split Cargo features into `pdf` (native text/tables) and `pdf-ocr` (enabling `pdf`,
    `hayro`, `rten`, and codec header preflight).
  - Narrow the reproducibility guarantee to exact bit-for-bit equality for a fixed
    runtime, model SHA-256 set, build, and CPU execution path across repeats and worker
    counts; state that cross-ISA drift is a bounded validation target rather than
    guaranteed bit-for-bit equality across rounding boundaries.
- **[#460](https://github.com/andrew3stedall/iresiphi/issues/460) (Read one scanned PDF page with local OCR):**
  - Pin `rten = "=0.28.0"` (`default-features = false`, `onnx_format`,
    `prepack_weights(true)`), `hayro = "=0.10.0"`, `PP-OCRv5_mobile_det`,
    `en_PP-OCRv5_mobile_rec`, and `en_dict.txt` (three binding paths: `det_model`,
    `rec_model`, `rec_dict`).
  - Set default `dpi = 200` (300 DPI override), DBNet `limit_side_len = 1280`, and
    recognizer `rec_min_width = 96` (multiple of 32).
  - Implement **rotated `minAreaRect` DBNet polygon scoring + 4-corner perspective crop
    warp** (not axis-aligned boxes) and validate skewed-scan accuracy and word geometry.
  - Implement OCR `words` mode via `ctc_ink` (CTC timestep alignment + vertical
    ink-projection valley refinement + vertical margin trim, inverse-mapped to visual PDF
    points) and document approximate box tolerance vs native text (`<= 2–3 pt`).
  - Multiply DPI scaling by `/UserUnit` when present on a page dictionary.
- **[#461](https://github.com/andrew3stedall/iresiphi/issues/461) (Read many scanned PDF pages within limits):**
  - Enforce **mandatory pre-decode image preflight** before `hayro::render_into`: check
    XObject `/Width`/`/Height`, CCITT `/Columns`/`/Rows`, header-only
    `hayro_jpeg2000::Image::new`, `hayro_jbig2::Page::new_embedded` with tight
    `memory_limit`, contradictory dict-vs-codec dimensions, and checked `u16` /
    `pdf_render_bytes` bounds.
  - Budget **~200 MiB incremental peak RSS per concurrent OCR worker** plus model
    baseline (~30 MiB) and headroom; cap concurrent OCR workers against memory limits.
  - Account for RTen's threading explicitly: constrain global pool initialization
    (`RTEN_NUM_THREADS=1` or equivalent) and document OS thread count (`3` for `W = 1`;
    `2W + 2` for `W >= 2` spawned workers) separately from `<= W` active CPU threads when
    running `W` ordered page workers with per-worker 1-thread `ThreadPool`.
  - Add physical cross-CPU (x86_64 vs ARM64 / non-AVX2) reproducibility measurement to
    cross-platform qualification.
- **[#462](https://github.com/andrew3stedall/iresiphi/issues/462) (Choose native text or OCR per page):**
  - Disambiguate `3 Tr` from `7 Tr` (since `hayro-interpret` maps both to
    `DrawMode::Invisible`).
  - Combine font `/ToUnicode` inspection with `as_unicode() == None` and
    `U+FFFD`/PUA/control ratios; document `ocr: "always"` for cipher-shifted CMaps.
- **[#463](https://github.com/andrew3stedall/iresiphi/issues/463) (OCR only scanned parts of a mixed page):**
  - Use `hayro::render_into` with a translated `Affine` and cropped `RenderContext` so
    only uncovered bitmap regions are allocated and rasterized.
  - Track the `hayro-interpret` clip stack (`push_clip_path` / `push_clip_rect` /
    `pop_clip`) when computing `bitmap_area_threshold`.
- **[#464](https://github.com/andrew3stedall/iresiphi/issues/464) (Read fields and tables from scanned PDFs):**
  - Document observed OCR failure modes (`I/1` & `O/0` SKU confusions, monospaced comma
    spacing `€1, 200.00`) so raw-text observation retention and `min_confidence` tests
    cover realistic misreads.

---

## 11. Appendix: Fixture provenance, checksums, and commands

### Synthetic invoice fixtures (`fixtures/invoices/`, ReportLab + Ghostscript `10.08.0` @ 300 DPI master)

| Page | Split | Class & paper | Seed | Fonts (SIL OFL 1.1) | Words / Lines / Fields | `*_scan.pdf` SHA-256 |
| --- | --- | --- | --- | --- | --- | --- |
| `dev_01` | dev | `clean_ruled` (Letter) | 101 | LiberationSans | 166 / 74 / 47 | `b349aa3b7c3a53560810967357f915abe7d1b6be235c1032f9a077089d416b6f` |
| `dev_02` | dev | `clean_borderless` (A4) | 102 | LiberationSerif | 179 / 84 / 55 | `b290c7789bc6af355ae26841044dd61e2e8e6a336c09cdf779858547fcd77c23` |
| `dev_03` | dev | `clean_smallprint` (Letter, 7.2–8 pt, `€`) | 103 | LiberationSans | 233 / 114 / 79 | `3a7adc39b3a860fd40bfe703c599c51f4e713edfdb8fb81bf1a90c65eeecd72e` |
| `dev_04` | dev | `clean_wordbox_stress` (A4, `£`) | 104 | LiberationSans | 178 / 76 / 48 | `25ce8238e56e513b3c5deaa000507e81bb002e42d38d2d3007065ca514b24a1d` |
| `test_01` | held-out | `clean_sparse` (Letter) | 201 | LiberationSans | 127 / 54 / 31 | `5310770c6a7906d4eb45b8cef12d459ae8c4acd53c3aef264e7fa64620931fe7` |
| `test_02` | held-out | `clean_dense_ruled` (A4, wrapped) | 202 | LiberationSans | 238 / 108 / 71 | `8a0296bc014c223881a889a1e6eea8fe0f80121394d2e98bb025db41da2e0e45` |
| `test_03` | held-out | `clean_borderless_serif` (Letter) | 203 | LiberationSerif | 198 / 94 / 63 | `5368efa9852b1c5394c51a0ad0209a715f5d6e21065d455288df44fc8905986e` |
| `test_04` | held-out | `clean_wordbox_mono` (A4, `€`) | 204 | LiberationSans + Mono | 176 / 76 / 48 | `cef43deafa22cd2697bdc1e60c57cba3caf69b671062b38e77a59273e50033e2` |
| `test_05` | held-out | `clean_smallprint` (Letter, 7.2–7.8 pt, `£`) | 205 | LiberationSans | 235 / 114 / 79 | `e935f7d5232ff3cca26be6d6b39cc5c611f9941414573a1b2ba4f8cd2bfd53e6` |
| `test_06` | held-out | `degraded_ruled` (Letter, `+1.2°`, Q75) | 206 | LiberationSans | 181 / 84 / 55 | `4208a1fdc812042838a1a13e9de4f989e1661f0a1cd00fd1b435aa506e96bed4` |
| `test_07` | held-out | `degraded_borderless` (A4, `-1.0°`, Q70) | 207 | LiberationSerif | 179 / 84 / 55 | `2bdc762aac940fae84d5fc8eb96c83b36933ca2612243a6d4659db033970c998` |
| `test_08` | held-out | `degraded_rotated_cropped` (`/Rotate 90`, `/CropBox`, `+0.8°`, Q75) | 208 | LiberationSans | 162 / 74 / 47 | `5aaf4548462caed2c1b4f20e5624c70192ee175dbdf2275556828b17eed4828d` |

### Codec & API fixtures (`fixtures/codecs/`, `fixtures/api/`)

- `codec_ccitt_g4.pdf`: `7982b3de4a3b39c76b061ed37bd24655602108b56de17a874494ad0318d0999f` (`libtiff tiffcp 4.7.2 -c g4`)
- `codec_jbig2_generic.pdf`: `fcdfab0b50e1dad32a49a315f2e4badfc2eca4219e53a472f54ec7d552dab305` (from `LaurenzV/hayro` `generic_template0.jbig2`, `306b909c...`)
- `codec_jbig2_globals.pdf`: `22e3a264078b4fc9fb7871b9e118d60c44580944571c3dbac64ff4b0ddb5fd5f` (from `LaurenzV/hayro` `symbol_global.jbig2`, `e937cc1f...`)
- `codec_jpeg_rgb.pdf`: `a6897d9c36c710077884c24585c4aaeec370cc06ebbd1a9d4efa8810bdb4ab24`
- `codec_jpeg_gray.pdf`: `e1f5655f8d896d2c84bb05b4a451b33a5c93b4d3eb361e80e3880960836914a8`
- `codec_jpx.pdf`: `082fa36b2bdaad04ead4a12911b3fbad1c56e1d86c31ab43b6a2370fa04a6695` (`opj_compress -r 10`)
- `adv_ccitt_bomb_16k.pdf`: `c66ad166f08a67c4e74fd2fbaf077d284ec8cf5978f5e04734bcb7f154b69974`
- `adv_jpx_contradictory_4k.pdf`: `53b30138e0f89592742d0c9f9472e18da6b64e7d0b7f3c0ab9b59cf3e17424fe`
- `adv_jbig2_memory_page.pdf`: `f55bc7e14a83c3a9778966e3d10df26412e3c764f51f2fda6f20c88783496433`
- `adv_huge_page_u16.pdf`: `63ef34e96382a54a45ca79eaef35d90ed9348c96ddad34455e4e5f49294f69d5`
- `api_tr.pdf` / `api_unicode.pdf` / `api_images.pdf`: `796fca7f...` / `1317c027...` / `1939ea37...`

### Exact reproduction commands (in `~/.cache/iresiphi/pdf-ocr-459/`)

```bash
# 1. Dependency audit across all 4 release wheel targets
cargo metadata --locked --format-version 1 --filter-platform <target>

# 2. Generate synthetic fixtures & ground truth
uv run --no-project --python 3.12 --with reportlab --with pillow --with numpy \
  python3 fixtures/generate_fixtures.py

# 3. Build release harness & run operator compatibility probe
CARGO_TARGET_DIR=$HOME/.cache/iresiphi/pdf-ocr-459/target cargo build --release --manifest-path harness/Cargo.toml
target/release/pdf-ocr-spike probe

# 4. Run startup/load + 5-rep held-out alternating benchmark (Stage A)
python3 results/run_stage_a.py

# 5. Run multi-page memory scaling + determinism + TRACT_CPU_ISA matrix (Stage B)
python3 results/run_stage_b.py

# 6. Run 1 vs 4 concurrent page workers (RTen) and Hayro codec/API probes
RTEN_NUM_THREADS=1 target/release/pdf-ocr-spike par-workers --workers 4 --dpi 200
RTEN_NUM_THREADS=1 target/release/pdf-ocr-spike hayro-codecs
target/release/pdf-ocr-spike hayro-api
```

