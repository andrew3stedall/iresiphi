# PDF parsing, pure-Rust local OCR, and spatial extraction

> **Research note (December 2026).** Technical survey of primary sources for adding
> PDF and local-OCR source adapters to Iresiphi. Scope covers a 100% pure-Rust
> stack supporting both raw spatial extraction (words/lines/blocks with bounding
> boxes) and structured extraction (headers, anchor-relative regions, and tables)
> into format-agnostic recipes, with bounding boxes exposed both as projected data
> columns and inside per-line audit evidence. Grounded in Iresiphi's vocabulary
> ([CONTEXT.md](../../CONTEXT.md)) and runtime architecture
> ([Code map](../code-map.md)). For the empirical feasibility measurements, runtime
> and model selection, and go/no-go decision (#459), see
> [pdf-ocr-spike.md](pdf-ocr-spike.md).

Iresiphi separates a **source** (the format-agnostic dataset a recipe declares) from
its **source binding** (the concrete file, adapter, and settings used for a run) and
keeps every calculation deterministic, bounded by `Limits`, governed by `Policy`,
and backed by exact `Decimal`/`Int64` values and per-line audit evidence.
[CONTEXT.md](../../CONTEXT.md) · [src/model.rs](../../src/model.rs) ·
[src/evidence.rs](../../src/evidence.rs)

Extending this model to mixed digital and scanned PDFs requires four cooperating
layers: (1) pure-Rust PDF parsing, text/geometry decoding, and CPU rasterization;
(2) pure-Rust local OCR inference with controlled threading and permissive model
licensing; (3) per-page native-text vs. OCR classification and coordinate
normalization; and (4) declarative spatial/table extraction primitives and
field-level bounding-box provenance.

---

## 1. Pure-Rust PDF parsing, native text + bbox extraction, and CPU rasterization

The pure-Rust PDF ecosystem splits cleanly into low-level object/syntax parsers,
full content-stream interpreters + rasterizers, and layout/text extractors.

| Crate / project | Role | License | Page geometry (`MediaBox` / `CropBox` / `Rotate`) | Font / `ToUnicode` decoding | Image extraction & CPU rasterization |
| --- | --- | --- | --- | --- | --- |
| `hayro-syntax`, `hayro-interpret`, `hayro` ([LaurenzV/hayro](https://github.com/LaurenzV/hayro)) | Read-only PDF syntax parser, graphics/text interpreter (`Device` trait), and CPU rasterizer | `Apache-2.0 OR MIT` ([crates.io](https://crates.io/crates/hayro)) | `hayro_syntax::page::Page` exposes `media_box`, `crop_box`, `intersected_crop_box`, `rotation`, and `initial_transform` ([hayro-syntax docs](https://docs.rs/hayro-syntax/latest/hayro_syntax/)) | Decodes embedded fonts and `/ToUnicode` CMaps during interpretation; `Glyph::as_unicode()` yields Unicode for drawn glyphs ([hayro-interpret docs](https://docs.rs/hayro-interpret/latest/hayro_interpret/)) | Full pure-Rust CPU rasterizer (`hayro::render` -> `vello_cpu::Pixmap`); `Device::draw_image` intercepts raster/stencil images; companion pure-Rust decoders `hayro-jpeg2000`, `hayro-jbig2`, `hayro-ccitt` ([LaurenzV/hayro](https://github.com/LaurenzV/hayro)) |
| `lopdf` ([J-F-Liu/lopdf](https://github.com/J-F-Liu/lopdf)) | Low-level PDF object/dictionary/stream reader & writer | `MIT` ([docs.rs](https://docs.rs/lopdf/latest/lopdf/)) | Exposes raw page dictionaries and inherited `/MediaBox`, `/CropBox`, `/Rotate`; callers compute transforms manually ([J-F-Liu/lopdf](https://github.com/J-F-Liu/lopdf)) | Raw content-stream operator access (`Tj`, `TJ`, `Td`, `Tm`) and basic encoding helpers; complex CMap/CID/glyph-width layout is left to higher layers ([J-F-Liu/lopdf](https://github.com/J-F-Liu/lopdf)) | Raw stream extraction only; no CPU page rasterizer or JBIG2/JPEG2000 rendering pipeline ([J-F-Liu/lopdf](https://github.com/J-F-Liu/lopdf)) |
| `pdf-inspector` ([firecrawl/pdf-inspector](https://github.com/firecrawl/pdf-inspector)) | Fast PDF page classifier and position-aware text extractor | `MIT` ([firecrawl/pdf-inspector](https://github.com/firecrawl/pdf-inspector)) | Tracks X/Y text item coordinates and multi-column reading order ([firecrawl/pdf-inspector](https://github.com/firecrawl/pdf-inspector)) | Explicit CID/Type0 + `ToUnicode` CMap, UTF-16BE, UTF-8, and Latin-1 decoding; flags missing/broken `ToUnicode` mappings per item and page ([firecrawl/pdf-inspector](https://github.com/firecrawl/pdf-inspector)) | Inspection/extraction only; relies on an external rasterizer/OCR engine when `needs_ocr` triggers ([firecrawl/pdf-inspector](https://github.com/firecrawl/pdf-inspector)) |
| `oxidize-pdf` ([bzsanti/oxidizePdf](https://github.com/bzsanti/oxidizePdf)) | Pure-Rust PDF generator, parser, text/layout extractor | `MIT` ([crates.io](https://crates.io/crates/oxidize-pdf)) | Extracts positioned text spans and `BoundingBox` elements ([docs.rs](https://docs.rs/oxidize-pdf/latest/oxidize_pdf/)) | Built-in text extraction with font/encoding handling and spatial chunking ([bzsanti/oxidizePdf](https://github.com/bzsanti/oxidizePdf)) | Primarily structural extraction and generation rather than spec-complete rendering of complex transparency/JBIG2 scans ([bzsanti/oxidizePdf](https://github.com/bzsanti/oxidizePdf)) |
| `pdfraw` ([joacominatel/pdfraw](https://github.com/joacominatel/pdfraw)) | Layout-preserving text extractor over `lopdf` | Open-source over `lopdf` ([joacominatel/pdfraw](https://github.com/joacominatel/pdfraw)) | Explicitly normalizes non-zero `MediaBox` origins, `/Rotate`, and scaling matrices ([joacominatel/pdfraw](https://github.com/joacominatel/pdfraw)) | Focused on spatial alignment (e.g., right-aligned invoice numbers) atop `lopdf` ([joacominatel/pdfraw](https://github.com/joacominatel/pdfraw)) | No rasterizer ([joacominatel/pdfraw](https://github.com/joacominatel/pdfraw)) |

### Key architectural lessons from `hayro` and ISO 32000

1. **One interpreter, multiple devices.** `hayro-interpret` walks PDF page
   content streams, XObject forms, graphics state stacks (`q`/`Q`, CTM, clipping
   paths), text state (`Tm`, `Tlm`, `Tc`, `Tw`, `Tz`, `Tf`, `Tr`), and font
   decoding, emitting primitives into an abstract `Device` trait (`draw_glyph`,
   `draw_path`, `draw_image`, clipping/transparency groups).
   [hayro-interpret docs](https://docs.rs/hayro-interpret/latest/hayro_interpret/) ·
   [LaurenzV/hayro](https://github.com/LaurenzV/hayro)
   For Iresiphi, implementing a custom `Device` directly over `hayro-interpret`
   yields *both* positioned glyphs (with effective text-rendering matrix, clip
   state, and `Tr` visibility mode) *and* vector lines/rectangles (needed for
   `pdfplumber`-style ruled table detection) *and* image placement rectangles
   (needed for scanned-page coverage checks) from the exact same spec-compliant
   interpreter that `hayro::render` uses when rasterizing a page to a
   `vello_cpu::Pixmap` for OCR.
   [hayro docs](https://docs.rs/hayro/latest/hayro/)
2. **Scanned PDFs require pure-Rust legacy image codecs.** Enterprise scanned
   invoices and statements routinely embed monochrome scans compressed with
   CCITT Group 4 (`CCITTFaxDecode`) or JBIG2 (`JBIG2Decode`), and color scans
   with JPEG2000 (`JPXDecode`). `hayro` ships dedicated pure-Rust decoders for
   all three (`hayro-ccitt`, `hayro-jbig2`, `hayro-jpeg2000`), avoiding the
   common C-library trap (`openjpeg`, `jbig2dec`, `libtiff`).
   [LaurenzV/hayro](https://github.com/LaurenzV/hayro)
3. **Glyph vs. word bounding boxes.** PDF content streams position individual
   glyphs (or kerned `TJ` runs), not words. Following PDFium's distinction
   between `FPDFText_GetCharBox` (tight outline box) and
   `FPDFText_GetLooseCharBox` (font ascent/descent height by full character
   advance width), word assembly and table-cell intersection are much more
   stable when built on loose advance-width boxes rather than tight ink boxes
   (which vary wildly between `-`, `.`, and `M`).
   [PDFium `public/fpdf_text.h`](https://pdfium.googlesource.com/pdfium/+/refs/heads/main/public/fpdf_text.h)
4. **No built-in layout/word grouper in `hayro` itself.** `hayro-interpret`
   exposes glyph-level drawing calls and `Glyph::as_unicode()`, leaving word
   segmentation, line clustering, reading order, and table reconstruction to the
   host engine — which is desirable for Iresiphi because those rules become
   deterministic, testable, and configurable per binding.
   [hayro-interpret docs](https://docs.rs/hayro-interpret/latest/hayro_interpret/)

---

## 2. Pure-Rust local OCR engines and inference runtimes

Avoiding C/C++ dependencies rules out Tesseract (`leptonica`/`tesseract`),
ONNX Runtime (`ort`), OpenCV, and Alibaba MNN's C++ library. Four primary
pure-Rust paths exist for local CPU OCR:

| Stack | Runtime & model format | Detection / orientation / recognition architectures | Outputs (bbox & confidence) | Thread-pool control | Code & model licensing |
| --- | --- | --- | --- | --- | --- |
| **`ocrs` + `rten`** ([robertknight/ocrs](https://github.com/robertknight/ocrs), [robertknight/rten](https://github.com/robertknight/rten)) | Pure-Rust `rten` inference engine; loads ONNX / `.rten` via `Model::load_file` or `Model::load_mmap` ([rten docs](https://docs.rs/rten/latest/rten/)) | Semantic-segmentation text detector producing word `RotatedRect`s -> heuristic line grouping (`find_text_lines`) -> CRNN line recognizer with CTC decoding (`DecodeMethod`, `allowed_chars`, `alphabet`) ([ocrs-models](https://github.com/robertknight/ocrs-models), [ocrs docs](https://docs.rs/ocrs/latest/ocrs/)) | `OcrEngine` returns `RotatedRect` words and `TextLine` / `TextWord` / `TextChar` bounding boxes; explicit per-char/word confidence scores are **not** a first-class stable field in `TextChar` (tracked as open feature requests) ([ocrs docs](https://docs.rs/ocrs/latest/ocrs/), [ocrs repo](https://github.com/robertknight/ocrs)) | `rten` uses a dedicated internal Rayon `ThreadPool` defaulting to physical core count; controllable per run via `RunOptions::with_thread_pool` or globally via `RTEN_NUM_THREADS` ([rten docs](https://docs.rs/rten/latest/rten/), [rten repo](https://github.com/robertknight/rten)) | Code (`ocrs`, `rten`): `MIT OR Apache-2.0` ([crates.io](https://crates.io/crates/ocrs)). **Pre-trained `ocrs-models` weights: `CC-BY-SA-4.0`** (trained on HierText) ([ocrs-models](https://github.com/robertknight/ocrs-models)) |
| **`tract` + PaddleOCR ONNX** (e.g., [`pure-onnx-ocr`](https://github.com/siska-tech/pure-onnx-ocr), [`sonos/tract`](https://github.com/sonos/tract)) | Pure-Rust `tract-onnx` graph compiler & `SimplePlan` runtime; standard ONNX models ([sonos/tract](https://github.com/sonos/tract), [pure_onnx_ocr docs](https://docs.rs/pure_onnx_ocr/latest/pure_onnx_ocr/)) | PaddleOCR **PP-OCRv4 / PP-OCRv5** pipeline: **DBNet** (Differentiable Binarization) polygon detector + optional **PP-LCNet** orientation classifier (0°/180° line or 4-way page) + **SVTR** (Single Visual Model for Text Recognition) / CRNN with **CTC** head ([PaddleOCR](https://github.com/PaddlePaddle/PaddleOCR), [pure-onnx-ocr](https://github.com/siska-tech/pure-onnx-ocr)) | `OcrResult` exposes `text`, per-region `confidence` score (`[0.0, 1.0]`), and 4-vertex `Polygon` bounding boxes (supports skewed/rotated lines) ([pure_onnx_ocr docs](https://docs.rs/pure_onnx_ocr/latest/pure_onnx_ocr/)) | `tract_linalg::multithread` uses a scoped Rayon `Executor` (`multithread_tract_scope`); disabling the `multithread` Cargo feature or configuring a single-thread executor avoids nested pools cleanly ([tract_linalg docs](https://docs.rs/tract-linalg/latest/tract_linalg/)) | `tract`: `MIT OR Apache-2.0` ([sonos/tract](https://github.com/sonos/tract)); `pure-onnx-ocr`: `Apache-2.0` ([crates.io](https://crates.io/crates/pure-onnx-ocr)); **PaddleOCR code & weights: `Apache-2.0`** ([PaddleOCR](https://github.com/PaddlePaddle/PaddleOCR)) |
| **`rusto-rs`** ([byrizki/rusto-rs](https://github.com/byrizki/rusto-rs)) | Pure-Rust `rusto-nn` (MNN-format) or `.rten` backend with AVX2/AVX-512/NEON/WASM SIMD ([byrizki/rusto-rs](https://github.com/byrizki/rusto-rs)) | End-to-end PaddleOCR-compatible pipeline: whole-page orientation, UVDoc unwarping, DBNet detection, text recognition, and reading-order layout ([byrizki/rusto-rs](https://github.com/byrizki/rusto-rs)) | `TextResult` returns `text: String`, `score: f32` (`0.0..=1.0`), and 4-corner quad `box_points` ([rusto docs](https://docs.rs/rusto-core/latest/rusto_core/)) | Native Rust backend without OpenCV/C++ runtime ([byrizki/rusto-rs](https://github.com/byrizki/rusto-rs)) | `rusto-core`: `MIT` ([byrizki/rusto-rs](https://github.com/byrizki/rusto-rs)); verify bundled model provenance per weight pack |
| **`candle` / `candle-onnx`** ([huggingface/candle](https://github.com/huggingface/candle)) | Pure-Rust CPU tensor engine (optional BLAS/CUDA/Metal); `candle-onnx` evaluates ONNX graphs ([huggingface/candle](https://github.com/huggingface/candle)) | General-purpose tensor/transformer runtime; suitable for running custom vision/OCR models or VLM decoders (e.g., `oar-ocr-vl`), less turnkey than `tract`/`rten` for arbitrary CNN/DBNet ONNX opsets ([crates.io `candle-onnx`](https://crates.io/crates/candle-onnx)) | Depends on model wrapper; full access to raw logits/probabilities for per-character CTC confidence | CPU ops dispatch via Rayon respecting `RAYON_NUM_THREADS` / `candle_core::utils::get_num_threads` ([huggingface/candle](https://github.com/huggingface/candle)) | `MIT OR Apache-2.0` ([huggingface/candle](https://github.com/huggingface/candle)) |

### Operational details that matter for Iresiphi

1. **Avoid nested Rayon oversubscription inside `src/parallel.rs`.**
   Iresiphi runs work on its own scoped `std::thread` workers (`MAX_WORKERS = 6`)
   via `parallel::ordered`, returning results in deterministic submission order
   so the first failure is thread-independent.
   [src/parallel.rs](../../src/parallel.rs)
   Both `rten` (which maintains an internal Rayon pool sized to physical cores)
   and `tract` (with default `multithread` enabled) spawn Rayon worker pools
   internally. Calling multi-threaded intra-op inference concurrently from 6
   page workers causes thread oversubscription and queueing contention (a known
   nesting pitfall documented in `rten` issues).
   [rten repo](https://github.com/robertknight/rten)
   Two clean patterns exist:
   - **Page-level parallelism (recommended for multi-page PDFs):** run each
     inference engine single-threaded per worker (`RunOptions::with_thread_pool`
     with 1 thread in `rten`, or `tract` built without `multithread` / single-thread
     executor) inside `parallel::ordered`. This guarantees bounded thread count
     (`<= workers()`), zero cross-pool contention, and deterministic page
     processing order.
   - **Single-page intra-op parallelism:** when a PDF has 1 page (or fewer pages
     than `workers()`), dispatch on 1 outer worker and hand an explicit bounded
     pool of size `workers()` to the inference runtime.
2. **Memory behavior and `Limits` accounting.**
   - `rten` supports `Model::load_mmap` to map model weights directly without
     duplicating weight buffers on the heap, whereas `tract` compiles ONNX into
     a static `TypedSimplePlan` with predictable intermediate tensor planning.
     [rten docs](https://docs.rs/rten/latest/rten/) ·
     [sonos/tract](https://github.com/sonos/tract)
   - Peak OCR RAM scales with the rasterized page image (`width * height * 3` or
     `4` bytes) plus DBNet feature-map activations (proportional to resized
     detection input resolution, e.g., `limit_side_len` 960–1536 px) and batched
     recognition crops. Bounding page raster DPI (e.g., 150–300 DPI) and max
     pixmap pixels per page lets Iresiphi enforce `Limits` before allocating.
3. **Model format, offline policy, and licensing.**
   - Iresiphi is `Apache-2.0` ([Cargo.toml](../../Cargo.toml)). Shipping or
     defaulting to **`Apache-2.0` PaddleOCR ONNX models** (PP-OCRv4/v5 DBNet +
     SVTR/CTC + optional PP-LCNet orientation) executed on `tract` or `rten`
     avoids the `CC-BY-SA-4.0` ShareAlike terms on `ocrs-models` weights, while
     also providing native 4-point polygons, line/page orientation classifiers,
     and per-region confidence scores needed for financial/invoice QA.
     [PaddleOCR](https://github.com/PaddlePaddle/PaddleOCR) ·
     [ocrs-models](https://github.com/robertknight/ocrs-models)
   - Under Iresiphi's offline/allowlisted `Policy`, OCR model weights must never
     be auto-downloaded at runtime; they must be loaded from an explicit path
     admitted under `Policy::allowed_read_roots` (or embedded/pinned), SHA-256
     fingerprinted, and recorded in the run manifest.
     [src/model.rs](../../src/model.rs) · [src/digest.rs](../../src/digest.rs)

---

## 3. Hybrid native-text vs. OCR page classification and coordinate normalization

### Per-page native text vs. OCR classification

Real-world document batches mix born-digital PDFs, pure image scans, OCR'd PDFs
with invisible text layers (`3 Tr`), and digitally generated PDFs whose subsetted
fonts lack working `/ToUnicode` maps. Primary implementations converge on four
concrete signals:

1. **ISO 32000-1 §9.10.2 Unicode mapping hierarchy and failure modes.**
   PDF content streams store font-specific character codes, not Unicode. ISO
   32000-1 §9.10.2 defines the mapping fallback: (a) `/ActualText` marked-content
   override (§14.9.4), (b) font `/ToUnicode` CMap stream, (c) standard encoding
   plus Adobe Glyph List (AGL) glyph names for simple fonts, or (d) standard CID
   character-collection mappings (`Adobe-GB1`, `Adobe-CNS1`, `Adobe-Japan1`,
   `Adobe-Korea1`). When a subsetted Type0/`Identity-H` font omits `/ToUnicode`
   or maps CIDs sequentially without Unicode equivalents, text operators exist
   and render visually, yet extraction emits `U+FFFD`, Private Use Area (`U+E000..=U+F8FF`),
   control characters, or shifted-ASCII cipher text ("glyph-offset cipher").
   [ISO 32000-2 sponsored standard (PDF Association)](https://pdfa.org/sponsored-standards/) ·
   [W3C PDF Techniques / ISO 32000-1 §9.10.2 & §14.9.4](https://www.w3.org/TR/WCAG20-TECHS/PDF.html)
2. **Broken-font and garbled-text detection (`firecrawl/pdf-inspector`).**
   Rather than treating "text operators present" as "digital page",
   `pdf-inspector` annotates extracted items with font-mapping provenance
   (`from_font_without_tounicode`), measures page-level missing-`ToUnicode`
   coverage (`tounicode_missing_width_fraction`), checks `U+FFFD` / unprintable
   ratios, and detects invisible OCR text layers (`3 Tr`), emitting explicit
   per-page `needs_ocr` reasons (`suspected_garbled_text`, `invisible_text_layer`,
   image-only scan).
   [firecrawl/pdf-inspector](https://github.com/firecrawl/pdf-inspector)
3. **Bitmap coverage and region-level OCR (`docling-project/docling`).**
   Docling exposes two primary knobs in `PdfPipelineOptions` / `OcrOptions`:
   `force_full_page_ocr: bool` (ignore programmatic text layer completely) and
   `bitmap_area_threshold: float` (default `0.05`, i.e., 5% of page area).
   `BaseOcrModel::get_ocr_rects` computes which bitmap regions on a page exceed
   the threshold and lack overlapping native text cells, allowing hybrid pages
   (digital header + scanned receipt image embedded on the same page) to OCR
   only the bitmap rectangles rather than discarding crisp native text.
   [docling-project/docling](https://github.com/docling-project/docling)
4. **Object-type inspection and invisible-text handling (PDFium & MuPDF).**
   - PDFium exposes `FPDFPageObj_GetType` (`TEXT`, `IMAGE`, `PATH`, `SHADING`,
     `FORM`) so a classifier can distinguish full-page raster scans from vector
     pages without rasterizing first.
     [PDFium `public/fpdf_edit.h`](https://pdfium.googlesource.com/pdfium/+/refs/heads/main/public/fpdf_edit.h)
   - ISO 32000 defines text rendering mode `3 Tr` ("neither fill nor stroke")
     used by searchable-PDF OCR overlays. An adapter must expose an explicit
     binding policy for `3 Tr` text: `trust` (accept embedded OCR layer),
     `ignore_and_re_ocr` (discard `3 Tr` glyphs and run Iresiphi's deterministic
     local OCR so output does not depend on an unknown upstream scanner), or
     `auto` (fallback on quality checks).
     [ISO 32000-2 (PDF Association)](https://pdfa.org/sponsored-standards/)

### Coordinate-space normalization

PDF user space and raster/OCR pixel space have opposite vertical axes, optional
non-zero origins, optional `/UserUnit` scaling, and page-level `/Rotate`:

1. **Visible page box and origin.**
   Under ISO 32000, every page has a `/MediaBox` `[llx, lly, urx, ury]` in
   default user-space units (`1/72` inch, multiplied by optional `/UserUnit`,
   default `1.0`), and an optional `/CropBox` (defaulting to `/MediaBox`,
   intersected with `/MediaBox` when rendering). Both boxes may have non-zero
   `llx`/`lly` origins, and their Y-axis points **upward** from bottom-left.
   [ISO 32000-2 (PDF Association)](https://pdfa.org/sponsored-standards/) ·
   [hayro-syntax docs](https://docs.rs/hayro-syntax/latest/hayro_syntax/)
2. **Page `/Rotate` (0°, 90°, 180°, 270° clockwise).**
   - **PDFium** converts between bottom-left page user space and top-left device
     pixels via `FPDF_PageToDevice(page, start_x, start_y, size_x, size_y, rotate, page_x, page_y, ...)`
     and exposes page rotation via `FPDFPage_GetRotation`.
     [PDFium `public/fpdfview.h`](https://pdfium.googlesource.com/pdfium/+/refs/heads/main/public/fpdfview.h)
   - **MuPDF / PyMuPDF** defines `page.rect` as the rotated, top-left-origin
     visible `cropbox` starting at `(0, 0)`, and provides `page.rotation_matrix`
     and `page.derotation_matrix` to map bidirectionally between unrotated PDF
     user space and visual top-left space.
     [PyMuPDF Page docs](https://pymupdf.readthedocs.io/en/latest/page.html)
   - **Docling (`docling-core`)** makes the coordinate origin explicit on every
     box (`CoordOrigin.TOPLEFT` vs `CoordOrigin.BOTTOMLEFT`) and provides
     `BoundingBox.to_top_left_origin(page_height)` /
     `to_bottom_left_origin(page_height)` so callers never guess which axis
     convention a box uses.
     [docling-core](https://github.com/docling-project/docling-core)
3. **Canonical normalization for hybrid digital + OCR pages.**
   When both native PDF extraction and OCR emit tokens on the same (or sibling)
   pages, both pipelines must project into a **single visual canonical frame**
   anchored at the **top-left of the rotated, intersected `CropBox`**:
   - **Canonical PDF-point coordinates (`x0, y0, x1, y1` in visual points,
     top-left origin):** apply `hayro`'s `initial_transform` (translating
     `CropBox` origin, applying `/Rotate`, and flipping Y) to native glyph
     boxes; divide OCR pixel coordinates by `(dpi / 72.0)` (accounting for any
     `UserUnit`) to land in the exact same visual point frame.
   - **Resolution-independent normalized coordinates (`[0, 1]`):** divide visual
     `(x, y)` by rotated `CropBox` `(width, height)`, matching AWS Textract
     `BoundingBox` and Google Document AI `normalizedVertices`. This makes
     anchor-relative templates and UI highlight overlays invariant to OCR DPI.
     [AWS Textract `BoundingBox`](https://docs.aws.amazon.com/textract/latest/dg/API_BoundingBox.html) ·
     [Google Document AI `Document`](https://cloud.google.com/document-ai/docs/reference/rest/v1/Document)

---

## 4. Spatial & structured extraction primitives and provenance schemas

### 4.1 Deterministic spatial & table extraction: `pdfplumber`

`pdfplumber` ([jsvine/pdfplumber](https://github.com/jsvine/pdfplumber)) is the
reference deterministic (non-ML) spatial extraction model for PDFs. Its core
primitives translate directly into declarative binding settings:

- **Spatial scoping operators** (all coordinates in `(x0, top, x1, bottom)`
  top-left points, with `relative=True` supporting nested relative crops and
  `strict=True` validating containment):
  - `crop(bbox)`: retains objects intersecting `bbox` and clips them to `bbox`.
  - `within_bbox(bbox)`: retains only objects **entirely** inside `bbox`.
  - `outside_bbox(bbox)`: retains only objects **entirely** outside `bbox`.
  [jsvine/pdfplumber](https://github.com/jsvine/pdfplumber)
- **Axis-independent table grid construction (`table_settings`):**
  - `vertical_strategy` and `horizontal_strategy` are configured independently
    from `{"lines", "lines_strict", "text", "explicit"}`. Financial statements
    frequently need `horizontal_strategy="text"` (row alignment) paired with
    `vertical_strategy="lines"` or `"explicit"` (known column boundaries).
  - Explicit guides (`explicit_vertical_lines`, `explicit_horizontal_lines`)
    allow deterministic fixed-column or anchor-derived column splits even on
    borderless tables.
  - Geometric tolerances repair imperfect PDF vector strokes before cell
    assembly: `snap_tolerance` (`snap_x_tolerance`, `snap_y_tolerance`, default
    `3` pt) merges near-collinear parallel edges; `join_tolerance`
    (`join_x_tolerance`, `join_y_tolerance`, default `3` pt) bridges broken
    collinear line segments; `intersection_tolerance` (`intersection_x_tolerance`,
    `intersection_y_tolerance`, default `3` pt) allows near-miss orthogonal
    corners to form cells; `edge_min_length`, `min_words_vertical`, and
    `min_words_horizontal` filter noise.
  [jsvine/pdfplumber](https://github.com/jsvine/pdfplumber)

### 4.2 Unified document & provenance model: IBM `Docling` / `docling-core`

`docling-core` ([docling-project/docling-core](https://github.com/docling-project/docling-core))
separates logical document structure from visual provenance in `DoclingDocument`:

- **`BoundingBox` & `CoordOrigin`:** `{ l, t, r, b, coord_origin: TOPLEFT | BOTTOMLEFT }`
  with explicit conversion helpers (`to_top_left_origin`, `to_bottom_left_origin`).
- **`ProvenanceItem`:** `{ page_no: int, bbox: BoundingBox, charspan: (int, int) }`.
  Every logical item (`TextItem`, `TableItem`, etc.) carries a list `prov: list[ProvenanceItem]`,
  allowing one logical item (such as a wrapped paragraph or a table continuing
  across a page break) to cite multiple pages and rectangles cleanly.
- **`TableData` & `TableCell`:** Represents tables as a flat list of `TableCell`
  objects with explicit grid dimensions (`num_rows`, `num_cols`) and half-open
  0-based grid intervals (`start_row_offset_idx`, `end_row_offset_idx`,
  `start_col_offset_idx`, `end_col_offset_idx`), semantic role booleans
  (`column_header`, `row_header`, `row_section`), `text`, and optional cell-level
  `bbox`. Half-open spans make merged-cell validation (`end > start`, non-overlap)
  and rectangular materialization unambiguous.
  [docling-core](https://github.com/docling-project/docling-core)

### 4.3 Cloud IDP schemas for anchor-relative extraction, multi-page tables, and field provenance

Three major cloud document APIs converge on a small set of proven provenance and
extraction-schema patterns worth borrowing (implemented locally without cloud
calls):

| Concept | AWS Textract | Azure Document Intelligence (`AnalyzeResult`) | Google Cloud Document AI (`Document`) |
| --- | --- | --- | --- |
| **Geometry** | `Geometry` has both coarse axis-aligned `BoundingBox` (`Left, Top, Width, Height` in `[0,1]`) and fine `Polygon` (`[{X, Y}]`) + `RotationAngle` ([API_Geometry](https://docs.aws.amazon.com/textract/latest/dg/API_Geometry.html)) | `boundingRegions[]` of `{ pageNumber (1-based), polygon: [x1,y1,...] }` clockwise from top-left, paired with page `{ width, height, unit: "inch" \| "pixel" }` ([Azure Layout schema](https://learn.microsoft.com/en-us/azure/ai-services/document-intelligence/prebuilt/layout)) | `BoundingPoly` with `normalizedVertices` (`[0,1]`) and/or pixel `vertices` inside `PageAnchor.pageRefs[]` (`page`, `layoutType`, `boundingPoly`, `confidence`) ([Document AI `Document`](https://cloud.google.com/document-ai/docs/reference/rest/v1/Document)) |
| **Text span linkage** | Graph of `Block`s (`PAGE` -> `LINE` -> `WORD`, `TABLE` -> `CELL` / `MERGED_CELL`) linked by `Relationships` (`CHILD`, `MERGED_CELL`, `VALUE`) ([API_Block](https://docs.aws.amazon.com/textract/latest/dg/API_Block.html)) | Master `content` string indexed by `spans: [{ offset, length }]` on every word, line, paragraph, cell, and field ([Azure Layout schema](https://learn.microsoft.com/en-us/azure/ai-services/document-intelligence/prebuilt/layout)) | Master `Document.text` indexed by `TextAnchor.textSegments: [{ startIndex, endIndex }]` ([Document AI `Document`](https://cloud.google.com/document-ai/docs/reference/rest/v1/Document)) |
| **Tables & multi-page continuation** | `TABLE` -> `CELL` (`RowIndex`, `ColumnIndex`, `RowSpan`, `ColumnSpan`) + `MERGED_CELL`; multi-page table stitching performed by grouping tables with compatible column headers across consecutive pages ([API_Block](https://docs.aws.amazon.com/textract/latest/dg/API_Block.html)) | `tables[]` with `rowCount`, `columnCount`, `cells[]` (`rowIndex`, `columnIndex`, `rowSpan`, `columnSpan`, `kind: columnHeader \| content`), and multi-entry `boundingRegions[]` spanning multiple pages ([Azure Layout schema](https://learn.microsoft.com/en-us/azure/ai-services/document-intelligence/prebuilt/layout)) | `Table` with explicit `headerRows[]` and `bodyRows[]`; cells carry `rowSpan`, `colSpan`, `layout` ([Document AI `Document`](https://cloud.google.com/document-ai/docs/reference/rest/v1/Document)) |
| **Anchor / key-value & nested line items** | `KEY_VALUE_SET` (`KEY` -> `VALUE` relationship) and `AnalyzeExpense` (`SummaryFields` + `LineItemGroups`) ([API_Block](https://docs.aws.amazon.com/textract/latest/dg/API_Block.html)) | `keyValuePairs[]` (`key`, `value`, each with `boundingRegions`, `spans`, `confidence`) ([Azure Layout schema](https://learn.microsoft.com/en-us/azure/ai-services/document-intelligence/prebuilt/layout)) | Recursive `Entity` (`type`, `mentionText`, `normalizedValue`, `confidence`, `pageAnchor`, `textAnchor`, nested `properties[]` for invoice line items) ([Document AI `Document`](https://cloud.google.com/document-ai/docs/reference/rest/v1/Document)) |

Two schema patterns stand out for Iresiphi:

1. **Multi-region provenance per field and per record.** Just as Azure's
   `boundingRegions[]`, Docling's `prov[]`, and Document AI's
   `pageAnchor.pageRefs[]` are *arrays*, a single projected Iresiphi field (e.g.,
   a wrapped multi-line description or a key-value field whose label and value
   are both audited) or a single multi-page table record may span multiple boxes
   or pages. Modeling per-field provenance as a list of `{ page, bbox, method, confidence? }`
   (with a compact union bbox for scalar projected columns) handles both
   single-box tokens and wrapped multi-line cells cleanly.
2. **Anchor-relative region rules for deterministic, format-agnostic recipes.**
   In business documents (invoices, bills of lading, statements), fixed
   absolute coordinates break whenever a header grows by one line. Combining
   `pdfplumber`'s `crop` / `within_bbox` with **anchor-relative regions** (find
   a label token matching a literal/regex such as `"Invoice Total"` or `"Bill To"`,
   then read a relative search box right-of / below / bounded by a stop-anchor,
   or start a table below a header-row anchor and stop above a footer-row anchor
   like `"Subtotal"`, continuing across page breaks when column geometry or
   repeated headers match) keeps the recipe itself format-agnostic (`Source`
   declares logical fields like `invoice_no`, `line_amount`) while the PDF
   **binding settings** hold all layout coordinates, strategies, and tolerances.

---

## 5. Methods worth borrowing for Iresiphi

| Inspired method & primary source | Target Iresiphi layer | Concrete design fit |
| --- | --- | --- |
| **`hayro-interpret` `Device` trait + `hayro::render` + pure-Rust codecs** ([LaurenzV/hayro](https://github.com/LaurenzV/hayro)) | New `Adapter::Pdf` reader (`src/adapters/`) | Implement one `Device` that captures glyphs (`Glyph::as_unicode()` + `Tr` mode + effective transform), vector lines/rects (for ruled tables), and image rects in a single pass; call `hayro::render` only for pages/regions routed to OCR. `Apache-2.0 OR MIT` matches Iresiphi's `Apache-2.0` license. |
| **Per-page hybrid classifier: missing-`ToUnicode` ratio + `3 Tr` policy + bitmap area threshold** ([firecrawl/pdf-inspector](https://github.com/firecrawl/pdf-inspector), [docling](https://github.com/docling-project/docling)) | PDF binding settings (`src/adapters/bindings.rs`) & page preflight | Support explicit binding mode `ocr: "never" \| "auto" \| "always"` plus `invisible_text: "trust" \| "ignore" \| "auto"`. In `"auto"`, route a page (or unannotated bitmap rect) to OCR when text coverage is empty, `ToUnicode` failure / `U+FFFD` ratio exceeds threshold, or un-covered bitmap area exceeds `bitmap_area_threshold`. Record per-page classification (`native` vs. `ocr` + reason) in run manifest/evidence. |
| **`tract` (or `rten`) running `Apache-2.0` PaddleOCR ONNX (DBNet + PP-LCNet ori + SVTR/CTC)** ([sonos/tract](https://github.com/sonos/tract), [PaddleOCR](https://github.com/PaddlePaddle/PaddleOCR), [pure-onnx-ocr](https://github.com/siska-tech/pure-onnx-ocr)) | Optional pure-Rust OCR feature (`Cargo.toml`), `Policy` & `src/parallel.rs` | Gate behind an optional Cargo feature (like `snowflake`). Require local model paths admitted under `Policy::allowed_read_roots` (never auto-download), SHA-256 hash model files via `src/digest.rs`, and run intra-op single-threaded inside `parallel::ordered` (`MAX_WORKERS = 6`) to prevent nested Rayon oversubscription while preserving deterministic page order and first-error reporting. Prefer `Apache-2.0` PaddleOCR weights over `CC-BY-SA-4.0` `ocrs-models`. |
| **Shared parsed PDF + page-OCR snapshot per `DocumentKey`** ([`src/adapters/snapshots.rs`](../../src/adapters/snapshots.rs)) | `src/adapters/snapshots.rs` | Mirror `open_databases` and `nested_owners`: when multiple recipe sources bind to the same PDF (e.g., `invoice_header` region source + `invoice_lines` table source + raw `tokens` source), parse, classify, and OCR each referenced page once per `DocumentKey` and share immutable page data across all sources. |
| **Canonical top-left rotated `CropBox` coordinate frame, quantized to exact types** ([PDFium](https://pdfium.googlesource.com/pdfium/+/refs/heads/main/public/fpdfview.h), [docling-core](https://github.com/docling-project/docling-core), [AWS Textract](https://docs.aws.amazon.com/textract/latest/dg/API_BoundingBox.html)) | Exact types (`src/model.rs`, `src/adapters/values.rs`) | Normalize both native PDF points and OCR pixel boxes into visual top-left rotated `CropBox` space (both points and `[0, 1]` page-normalized). Quantize projected bbox columns (`x0, y0, x1, y1`, confidence) at the adapter boundary into fixed-scale exact `Decimal` (e.g., scale 2 for points, scale 6 for normalized `[0,1]`) or `Int64` milli-points — preserving Iresiphi's no-float invariant just like `adapters/xlsx.rs` quantizes IEEE-754 workbook cells ([Code map](../code-map.md)). |
| **`pdfplumber` table strategies/tolerances + anchor-relative crops + multi-page table continuation** ([jsvine/pdfplumber](https://github.com/jsvine/pdfplumber), [Azure Document Intelligence](https://learn.microsoft.com/en-us/azure/ai-services/document-intelligence/prebuilt/layout)) | PDF binding settings (`src/adapters/bindings.rs`) | Keep recipes format-agnostic (`Source` declares business columns + optional spatial columns). Put extraction mode (`words` / `lines` / `blocks` / `regions` / `table`), `vertical_strategy`/`horizontal_strategy` (`lines`, `text`, `explicit`), snap/join/intersection tolerances, anchor-relative region boxes, and multi-page continuation rules in binding `settings` so `binding_identity` hashes them cleanly and recipes stay reusable across CSV, XLSX, and PDF. |
| **`Docling` `ProvenanceItem` + half-open `TableCell` spans + Textract/Document AI multi-region field provenance** ([docling-core](https://github.com/docling-project/docling-core), [Document AI](https://cloud.google.com/document-ai/docs/reference/rest/v1/Document)) | `SourceReference` & `src/evidence.rs` | Give every PDF record a compact deterministic `SourceReference.location` (e.g., `page:3 table:1 row:12` or `page:3 word:47`, prefixed with `file:N ` for multi-file bindings, preserving `SourceReference::place()`). Attach optional per-field provenance (list of `{ page, bbox, source: "native" \| "ocr", confidence? }`) inside evidence records (`src/evidence.rs`, omitted when unused so existing JSON/CSV evidence and hashes stay unchanged) alongside optional projected bbox columns on the row itself. |
| **Up-front, incremental page/pixmap/token budgets** ([`src/model.rs` `Limits`](../../src/model.rs)) | `Limits` (`src/model.rs`) & `src/adapters/budgets.rs` | Mirror `xlsx_bytes` and `worksheet_cells`: add explicit PDF/OCR ceilings (e.g., max pages, max decompressed stream bytes, max rasterized pixmap bytes per page / total, max extracted tokens/cells) checked incrementally per page before allocating pixel buffers or running OCR, failing fast with `RESOURCE_LIMIT` and respecting `cancel: &AtomicBool`. |
