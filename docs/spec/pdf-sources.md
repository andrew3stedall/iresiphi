# Specification: Pure-Rust PDF and local OCR source adapter with bounding-box provenance

Issue: https://github.com/andrew3stedall/iresiphi/issues/444  
Research note: [pdf-ocr-sources.md](../research/pdf-ocr-sources.md)

## Problem Statement

Operations and data engineers reconciling invoices, statements, delivery dockets, and rate schedules regularly receive authoritative source documents as PDFs—ranging from digitally generated PDFs with embedded vector text to scanned image PDFs and mixed hybrid documents. Today, Iresiphi can bind structured formats (JSON, NDJSON, CSV, XLSX, SQLite, Parquet, Arrow, PostgreSQL, and Snowflake), forcing engineers who receive PDFs to build fragile external preprocessing scripts (often in Python with C/C++ bindings like Tesseract, PDFium, or cloud OCR APIs) to convert PDFs into temporary CSV or JSON files before running a recipe.

That preprocessing breaks Iresiphi's core guarantees:

- **Loss of visual traceability:** Once a PDF is flattened into an intermediate file, output rows and audit evidence can no longer point back to the exact page and bounding-box region where each record and field originated on the source document.
- **Format-coupled workflows:** Engineers cannot reuse the same saved recipe across suppliers who deliver CSV, JSON, and PDF inputs without maintaining external conversion pipelines.
- **Uncontrolled performance, dependencies, and reproducibility:** External OCR stacks introduce non-deterministic concurrency, C/C++ wheel-packaging friction across Linux, macOS, and Windows, untracked model provenance, silent network downloads, and unbounded raster memory usage.

## Solution

Add a feature-gated, 100% pure-Rust `pdf` source adapter to Iresiphi that reads digitally generated, scanned, and hybrid PDF documents directly into Iresiphi's columnar executor with exact bounding-box geometry and local OCR.

- **Format-agnostic recipes, expressive PDF bindings:** Recipes continue to declare logical sources, projections, record identity, grain, relationships, and outputs unchanged. All PDF layout, OCR, coordinate, and extraction rules live in the runtime source binding so the same saved recipe can bind to CSV, JSON, XLSX, or PDF deliveries without changing its canonical hash.
- **Hybrid native-text and local OCR pipeline:** Each page is inspected in a single pure-Rust pass to capture embedded glyphs, vector table lines, and image placements. Clean digital pages use native text directly; image-only scans, pages with broken Unicode font mappings, uncovered raster regions, or untrusted invisible OCR overlays fall back automatically (or by explicit policy) to local pure-Rust rasterization and local neural OCR using allowlisted, SHA-256-fingerprinted on-disk model weights.
- **Both raw spatial and structured document extraction:** A PDF source binding can project raw spatial primitives (`words`, `lines`, or `blocks` with exact coordinates and confidence) for inspection and downstream pipelines, or structured business records (`regions` and `table` extraction using coordinate zones, anchor-relative rules, axis-independent line/text/explicit table grids, and multi-page table continuation) for direct reconciliation.
- **Bounding boxes as both data and audit evidence:** Coordinates and OCR confidence are quantized at the adapter boundary into exact `Decimal` or `Int64` projected columns (preserving Iresiphi's no-float invariant) and recorded as both compact record-level source record references and multi-region per-field provenance inside run evidence and output bundles.
- **Controlled Rust performance and safety:** Page parsing, rasterization, and single-threaded intra-op OCR execute across Iresiphi's deterministic ordered worker pool with bounded per-page raster buffers, shared parsed-PDF snapshots across multiple sources reading the same file, cooperative cancellation, and incremental resource limits checked before allocating.

## User Stories

1. As a reconciliation engineer, I want to bind a PDF source to an existing format-agnostic recipe, so that I can reconcile supplier PDF invoices against CSV or database rate cards without changing the recipe or its canonical hash.
2. As a reconciliation engineer, I want to bind a list of multiple PDF files to one source, so that a batch of monthly supplier invoices is read in deterministic file and page order as a single logical dataset.
3. As a reconciliation engineer, I want a single recipe to bind both an invoice-header source (at document grain) and an invoice-line source (at line-item grain) to the same PDF files while parsing and OCRing each page only once, so that multi-grain extraction stays fast and consistent.
4. As a data engineer, I want to extract raw spatial records at word, line, or block granularity with exact bounding boxes, page numbers, extraction origin, and confidence scores, so that I can build downstream spatial workflows or inspect document layout directly in Iresiphi.
5. As a reconciliation engineer, I want to extract header fields using fixed coordinate regions or anchor-relative rules (such as finding a label like "Invoice #" and reading right-of or below it up to a stop anchor), so that templates survive minor vertical shifts across deliveries.
6. As a reconciliation engineer, I want to extract structured tables using independent vertical and horizontal strategies (`lines`, `lines_strict`, `text`, or `explicit` guides) with configurable geometric tolerances, so that both ruled tables and borderless financial schedules parse reliably.
7. As a reconciliation engineer, I want tables that span consecutive pages to stitch into one continuous record stream using explicit continuation rules and header/footer stop anchors (such as stopping above "Subtotal"), so that multi-page statements do not drop rows or ingest page footers as line items.
8. As a reconciliation engineer, I want to scope extraction with page ranges and spatial crop/inclusion/exclusion boxes (`crop`, `within_bbox`, `outside_bbox`), so that headers, logos, watermarks, and page numbers do not pollute extracted records.
9. As a data engineer, I want both native digital PDFs and scanned image PDFs to work through one hybrid adapter (`ocr: "auto" | "never" | "always"`), so that born-digital pages run at native-text speed while scanned pages automatically fall back to local OCR.
10. As a data engineer, I want pages with broken or missing Unicode font mappings (emitting replacement characters or unmapped glyphs) to be detected automatically and routed to local OCR in `"auto"` mode, so that garbled digital PDFs do not silently produce corrupt business keys or amounts.
11. As a reconciliation engineer, I want explicit control over invisible text layers (`3 Tr` searchable-PDF overlays: `trust`, `ignore`, or `auto`), so that I can discard unreliable upstream scanner OCR and enforce Iresiphi's own deterministic local OCR when required.
12. As a reconciliation engineer, I want hybrid pages that mix native digital headers with embedded scanned raster images to run OCR on uncovered bitmap regions exceeding a configurable area threshold, so that crisp native text is preserved while embedded scans are still read.
13. As a data engineer, I want rotated pages (90°, 180°, 270°) and PDFs with non-zero crop boxes or custom user units to normalize automatically into one visual top-left coordinate frame shared by both native text and OCR, so that bounding boxes and extraction regions behave identically regardless of how a PDF was produced.
14. As a data engineer, I want to choose between visual PDF points and resolution-independent page-normalized `[0, 1]` coordinates in the binding settings, so that spatial rules stay invariant to OCR DPI changes when needed and match PDF point measurements when preferred.
15. As a reconciliation engineer, I want bounding-box coordinates and OCR confidence scores projected as exact `Decimal` or `Int64` columns (never floating point), so that spatial fields obey Iresiphi's exact scalar guarantees and round-trip deterministically across Rust, Python, and TypeScript.
16. As a reconciliation engineer, I want to project per-field OCR confidence and coordinate metadata onto output records alongside structured business values, so that recipe expressions can flag or route low-confidence OCR readings for human review instead of silently accepting them.
17. As a reconciliation engineer, I want a configurable minimum OCR confidence policy in the binding, so that unreadable scans either fail clearly or surface explicit diagnostics according to my run policy.
18. As an auditor, I want every record extracted from a PDF to carry a deterministic, human-readable source record reference naming the file, page, and extraction location, so that every reconciled and unresolved line traces directly back to the source PDF.
19. As an auditor, I want per-line audit evidence (`_evidence`, `_candidate_evidence`, and bundle evidence tables) to include optional multi-region per-field bounding-box provenance (page, bounding box, extraction method, and confidence) for PDF sources, so that a review UI can highlight the exact cell or header field on the original PDF page—even when one record spans multiple regions or pages.
20. As an auditor, I want the run manifest to record the PDF byte fingerprint, per-page native-vs-OCR classification counts and reasons, OCR engine settings (DPI, coordinate units, invisible-text policy), and the exact SHA-256 fingerprints of the local OCR model files used, so that any historical run can be audited and reproduced.
21. As an auditor, I want existing CSV, JSON, NDJSON, XLSX, SQLite, Parquet, Arrow, PostgreSQL, and Snowflake runs to produce byte-for-byte identical outputs, evidence schemas, and recipe hashes when PDF sources are not used, so that adding PDF support introduces zero regressions to existing audit baselines.
22. As a security-conscious platform engineer, I want local OCR model files to be loaded only from explicit paths admitted under `Policy::allowed_read_roots` with zero implicit network downloads at runtime, so that Iresiphi honors strict air-gapped and allowlisted execution environments.
23. As a platform engineer, I want PDF parsing, rasterization, and local OCR to be 100% pure Rust gated behind an optional Cargo feature, so that default builds stay lean and cross-platform wheels build cleanly without C/C++ runtime libraries like PDFium, Tesseract, OpenCV, or ONNX Runtime.
24. As a platform engineer, I want OCR inference to run single-threaded intra-op inside Iresiphi's ordered worker pool for multi-page documents (avoiding nested thread-pool oversubscription) while returning records and first errors in deterministic source order regardless of worker count, so that throughput scales predictably without thread thrashing or flaky errors.
25. As a platform engineer, I want explicit incremental resource limits for PDFs (encoded file bytes, max pages, max decompressed stream bytes, max rasterized pixmap bytes per page and aggregate, max extracted tokens, and retained columnar bytes) checked before allocating large page buffers, so that malformed or oversized PDFs fail fast with `RESOURCE_LIMIT` instead of exhausting host memory.
26. As a platform engineer, I want cooperative run cancellation to be checked between PDF pages and between OCR detection and recognition stages, so that long OCR batches abort promptly with `CANCELLED` and publish no partial bundle.
27. As an engineer onboarding a new supplier PDF, I want to run `inspect` on a PDF binding before writing a recipe, so that I can see page counts, native-vs-scanned page classification, detected spatial tables/columns, candidate types, and proposed key uniqueness while respecting `Policy::diagnostic_values`.
28. As an engineer preparing a scheduled run, I want bound `validate` and `explain` to verify PDF binding settings, file and model-path policy permissions, and OCR feature/model availability without running full-corpus OCR by default, so that preflight checks remain fast and explicit.
29. As a Python or TypeScript user, I want to declare PDF source bindings, run `inspect`/`validate`/`explain`/`run`, and receive exact typed results and PDF bounding-box evidence through the existing Python and Node surfaces, so that PDF sources feel first-class across all supported host languages.
30. As a reconciliation engineer, I want malformed numeric or date OCR strings to preserve the raw extracted text on the observation while surfacing structured, data-safe diagnostics (omitting raw values unless `diagnostic_values` is enabled), so that OCR misreads are diagnosable without leaking sensitive document contents in logs.

## Implementation Decisions

### Packaging, Feature Gating, and Licensing

- **Optional Cargo feature:** Gate the PDF and local OCR implementation behind an optional Cargo feature (following the same pattern as the optional Snowflake connector). When the feature is disabled, binding a source with the `pdf` adapter fails cleanly during bound validation/execution with `UNSUPPORTED_CAPABILITY` and clear remediation guidance.
- **100% pure-Rust dependency boundary:** Use pure-Rust crates only—no C/C++ FFI, no system shared libraries, and no bundled native binaries.
- **Permissive license alignment:** All Rust crates and default OCR model weights must be compatible with Iresiphi's `Apache-2.0` license. Do not depend on ShareAlike-licensed model weights (such as `CC-BY-SA-4.0` weight packs) for default or bundled behavior. Never embed large OCR model weights inside the Rust crate, Python wheels, or Node package; models live on disk as explicit runtime inputs.

### Pure-Rust PDF Engine and Page Acquisition

- **Unified single-pass PDF interpreter and rasterizer:** Build page acquisition on the pure-Rust `hayro` family (`hayro-syntax`, `hayro-interpret`, `hayro`, plus its pure-Rust `CCITTFaxDecode`, `JBIG2Decode`, and `JPXDecode` decoders). Implement a single custom interpreter device that collects three streams in one pass per page:
  1. Positioned glyphs with Unicode decoding, effective transform matrix, clip state, font-mapping health (detecting missing or failed `/ToUnicode` mappings), and text rendering mode (`Tr`).
  2. Vector paths classified into horizontal/vertical lines and rectangles (for deterministic ruled-table extraction).
  3. Placed raster/stencil image rectangles (for scanned-page and hybrid bitmap-coverage classification).
- **Reading order and thresholds of words:** A word ends at a space or at a gap wider than 0.1 em. The joined letters U+FB00 to U+FB06 are read as plain letters, and no other character is normalized. Words share a line when their baselines are at most 0.5 em apart, and raised or lowered text is a word of its own on the line of its neighbour, a glyph drawn twice at almost the same place counts once, and a block ends at a gap higher than the taller of the two lines beside it. Lines are read across columns, row by row, until columns are detected. When several fonts fit a text equally well, its box takes the largest ascent and the lowest descent among them.
- **Advance-width glyph geometry:** Compute glyph and assembled word boxes using font ascent/descent and full character advance width (loose character boxes) rather than tight ink outlines so word assembly and table-cell boundary checks remain stable across punctuation and numerals.
- **Selective rasterization:** Invoke CPU page rasterization only for pages (or uncovered bitmap sub-regions) routed to OCR. Rasterize at the binding's configured DPI, run OCR, extract compact spans, and drop the pixel buffer immediately so transient raster memory scales with active workers rather than total page count.

### Pure-Rust Local OCR Engine and Threading

- **Internal OCR engine abstraction:** Define a narrow internal OCR engine trait inside the PDF adapter accepting a rasterized page/crop buffer and returning ordered detected regions with 4-corner polygon, axis-aligned box, recognized UTF-8 text, and `[0, 1]` confidence score.
- **Default pure-Rust OCR runtime and model pipeline:** Implement the production backend using pure-Rust ONNX inference (`tract` or `rten`) executing `Apache-2.0` PaddleOCR ONNX pipelines (DBNet text detection, optional PP-LCNet orientation classification, and SVTR/CTC text recognition with character dictionary).
- **No nested thread-pool oversubscription:** Execute page acquisition across Iresiphi's existing deterministic ordered worker pool. Configure intra-op OCR inference to run single-threaded per worker when fanning out across multiple pages/files (disabling nested Rayon pools) so total concurrency stays strictly bounded by Iresiphi's worker limit and page results plus first errors are delivered in deterministic `(file, page, reading_order)` order. When a run processes a single page only, intra-op execution may use a bounded pool sized to Iresiphi's worker count.
- **Offline model admission and provenance:** Local OCR model files (directory or explicit detector/recognizer/dictionary paths declared in binding settings) must pass `Policy::allowed_read_roots` validation before opening. Never download models from the network. Compute SHA-256 fingerprints of every loaded model file and record engine identifier, DPI, model fingerprints, and per-page native/OCR counts inside the source-read metadata of the run manifest.

### Hybrid Page Classification and Canonical Geometry

- **Explicit hybrid classification policy:** Support binding settings `ocr` (`"auto"` default, `"never"`, `"always"`), `invisible_text` (`"auto"` default, `"trust"`, `"ignore"`), `bitmap_area_threshold` (default `0.05` of visible page area), and `broken_unicode_threshold` (ratio of unmapped/replacement glyphs triggering OCR fallback).
  - Under `ocr: "never"`, never require OCR model paths and never rasterize; rely solely on native text.
  - Under `ocr: "always"`, rasterize and OCR every selected page regardless of embedded text.
  - Under `ocr: "auto"`, trust native text when present and healthy, ignore or re-OCR `3 Tr` invisible text per `invisible_text`, fall back to full-page OCR when native text is absent or fails Unicode-mapping health checks, and run region-level OCR on uncovered image rectangles exceeding `bitmap_area_threshold` on hybrid pages.
- **Single canonical coordinate frame:** Normalize both bottom-left PDF user space (accounting for `/MediaBox`, intersected `/CropBox`, `/Rotate` in `{0, 90, 180, 270}`, and `/UserUnit`) and top-left OCR pixel space into one visual top-left coordinate frame rooted at `(0, 0)` of the rotated visible crop box.
- **Exact-type quantization at the adapter boundary:** Represent coordinates internally as exact fixed-point integers and expose projected geometry and confidence columns as exact `Decimal` (fixed scale: 2 decimal places for visual PDF points, 6 decimal places for page-normalized `[0, 1]` coordinates, 4 decimal places for `[0, 1]` confidence) or `Int64` (for 1-based page/line/block/row indices). No floating-point type enters Iresiphi's scalar model or columnar engine.

### Extraction Modes, Binding Settings, and Shared Snapshots

- **Adapter registration:** Extend the `Adapter` enum with `Pdf`, updating all exhaustive adapter matches (binding settings validation, capabilities reporting, cloud-prefix expansion where applicable, schema inspection, `inspect`, and columnar materialization).
- **Binding settings validation and identity:** Reject unknown or invalid PDF binding settings with `INVALID_BINDING` (consistent with CSV and XLSX). All PDF extraction settings participate in `binding_identity` hashing and `declared_format` manifest reporting.
- **Spatial extraction mode (`mode: "words" | "lines" | "blocks"`):** Emits one record per detected spatial unit in deterministic visual reading order with standard field names (`file`, `page`, `block_id`, `line_id`, `word_id` when applicable, `text`, `x0`, `y0`, `x1`, `y1`, `confidence`, `origin`).
- **Confidence of native text:** `confidence` is null for text that the file has, and left out of `field_locations`, because nothing was recognized.
- **Invisible text until it is classified:** Text drawn with `3 Tr` is skipped. A searchable scan therefore gives no words without an error, and the documentation warns of this.
- **Structured extraction mode (`mode: "document" | "table"`):** Projects business fields declared by a format-agnostic recipe `Source` using declarative binding settings:
  - Spatial page selection (`pages`) and scoping filters (`crop`, `within_bbox`, `outside_bbox`).
  - Document/header fields (`header_fields`) extracted via fixed coordinate regions or anchor-relative rules (literal/regex label match, search direction `right | below | left | above`, bounded offset box, optional stop anchor, optional extraction regex). Document-level header fields repeated onto table rows obey Iresiphi's existing measure-ownership semantics (marked non-additive context just like repeated JSON header fields).
  - Table extraction (`table`) supporting axis-independent `vertical_strategy` and `horizontal_strategy` (`lines`, `lines_strict`, `text`, `explicit`), explicit column/row guide coordinates, geometric tolerances (`snap_tolerance`, `join_tolerance`, `intersection_tolerance`, `edge_min_length`), header-row matching, half-open cell span normalization, stop anchors (e.g., stopping above totals/footers), and multi-page continuation across consecutive pages with matching column geometry or repeated headers.
  - Companion metadata projections (e.g., field confidence, page, or union bounding box) opt-in via binding field metadata mappings so recipes can inspect OCR quality in ordinary expressions.
  - Optional `min_confidence` policy controlling whether sub-threshold extractions fail the run, coerce to null (when nullable), or are surfaced via projected confidence columns.
- **Shared parsed-PDF snapshots:** Extend the shared-snapshot mechanism so that when multiple sources in one recipe bind to the same PDF file(s) with compatible page-acquisition settings (`ocr`, `dpi`, `invisible_text`, `models`), the PDF bytes are parsed, classified, and OCR'd once per document key, sharing an immutable page-layout snapshot across all projections and recording `shared_read` on each of the sources that share it.

### Provenance, Audit Evidence, and Compatibility

- **Recipe hash invariance:** Adding PDF adapter support introduces no required fields to the recipe document schema; all existing recipes keep their exact canonical JSON and SHA-256 hash.
- **Record-level `SourceReference.location`:** Assign every PDF record a compact, deterministic location string (for example `page:2 line:14` in spatial mode or `page:2 table:1 row:7` in structured mode, prefixed with `file:N ` for multi-file bindings), stored compactly in columnar place storage and formatted lazily on demand.
- **Multi-region per-field provenance in evidence:** Extend per-line evidence records (primary and candidate observations) with an optional per-field provenance map (`field_locations`, omitted from serialization when absent) mapping each projected field name to an ordered array of `{ page, bbox, origin, confidence? }` entries—supporting wrapped multi-line cells, multi-page records, and document headers combined with line items. Gate per-field provenance storage via a binding option (`field_bboxes`, defaulting to `true` for PDF bindings) and account for its in-memory columnar footprint inside `limits.retained_bytes`.
- **Evidence levels and non-PDF compatibility:** Per-field provenance respects `Policy::evidence` (`problems`, `full`, `full_compact`) identically to all other evidence fields. Non-PDF sources omit `field_locations` completely, preserving existing JSON and CSV evidence outputs and parity fixtures unchanged.

### Resource Limits, Cancellation, Diagnostics, and Surfaces

- **Incremental `Limits`:** Add explicit PDF/OCR limits to `Limits` (omitted from serialized defaults when unset, or carrying safe memory-scaled defaults) covering maximum pages per source (`pdf_pages`), maximum decompressed PDF stream bytes (`pdf_stream_bytes`), maximum raster pixmap bytes per page and aggregate (`pdf_render_bytes`), and maximum extracted spatial tokens/cells (`pdf_tokens`), alongside existing `file_bytes`, `input_bytes`, `field_bytes`, `anchor_rows`, `lookup_rows`, and `retained_bytes`. Check each limit incrementally before allocating page pixmaps or materializing rows, failing with `RESOURCE_LIMIT` naming the breached limit.
- **Cooperative cancellation:** Check the run cancellation token before each file, before each page, between native interpretation and rasterization, and between OCR detection and recognition stages, failing with `CANCELLED` without publishing partial bundles.
- **Diagnostics hygiene:** Malformed PDFs, encrypted/unsupported PDFs, missing/denied model paths, and invalid typed values produce structured diagnostics with `Phase::Source`, stable codes (`SOURCE_ACCESS`, `POLICY_DENIED`, `INVALID_BINDING`, `INVALID_DATA`, `RESOURCE_LIMIT`, `UNSUPPORTED_OPERATION`), bounded source-reference samples, and zero leaked raw document text unless `Policy::diagnostic_values` is enabled.
- **`inspect`, `validate`, `explain`, and host bindings:**
  - `inspect` on a PDF binding reports page summary metadata, native-vs-OCR classification, and spatial or table columns/types/key uniqueness using the same adapter settings path.
  - Bound `validate` (with default `data_checks="none"`) and `explain` verify binding settings, local file and model-path policy permissions, file size limits, and OCR feature availability without executing full-corpus OCR.
  - Expose the `pdf` binding helper and updated `Limits`/evidence types cleanly in the Python and Node/TypeScript bindings so Rust, Python, and TypeScript maintain parity.

## Testing Decisions

### What Makes a Good Test

Tests must verify externally observable behavior and contract invariants rather than private layout data structures or internal scheduling details. Every test should assert on public outputs: typed columnar values, exact `Decimal`/`Int64` geometry and confidence values, `SourceReference` locations, evidence records and bundle contents, run manifest metadata and fingerprints, structured diagnostic codes/phases/remediations (with data-leak checks under default `diagnostic_values = false`), limit enforcement, cancellation, and thread-independent determinism.

### Testing Seams

1. **Primary seam — Public `inspect` / `validate` / `explain` / `ExecutionContext::run` / `run_bundle` API (plus Python and Node binding parity):**
   - Feed real programmatically constructed PDF fixtures directly through the public API: clean digital text PDFs, rotated (`90°`/`180°`/`270°`) and non-zero `CropBox` PDFs, ruled and borderless multi-page table PDFs, PDFs with broken `/ToUnicode` maps, PDFs with `3 Tr` invisible text layers, image-only scanned PDFs, hybrid digital+image PDFs, and multi-file PDF batches.
   - Verify spatial mode (`words`/`lines`/`blocks`), structured mode (`document`/`table` with anchor-relative headers and multi-page continuation), exact coordinate/confidence quantization, shared-snapshot deduplication (`shared_read`) across multi-grain sources on the same PDF, recipe rebinding parity (identical recipe hash and reconciled output across CSV/JSON vs. PDF bindings), per-field multi-region provenance in `_evidence` and bundles under `problems`/`full`/`full_compact`, `Policy::allowed_read_roots` enforcement for both PDFs and model weights, `SourceRead` model SHA-256 and page-classification reporting, `Limits` (`RESOURCE_LIMIT`), cancellation (`CANCELLED`), and single-thread vs. multi-thread identical output and first-error ordering.
   - Execute full end-to-end local PaddleOCR ONNX model tests through this same public seam against real local model files when the local test-model fixture path is configured (keeping multi-megabyte binary weights out of the git repository).
2. **Narrow internal seam — Internal `OcrEngine` trait (`Pixmap -> Result<Vec<OcrRegion>>`):**
   - Provide a deterministic in-memory stub OCR engine behind this single internal trait seam so fast `cargo test` runs exercise the complete `hayro` rasterization → hybrid page/bitmap classifier → OCR invocation → coordinate normalization → confidence policy → spatial/table projection → shared snapshot → limits/cancellation → columnar storage → per-field evidence pipeline without requiring multi-megabyte ONNX weight files in git.

### Prior Art in the Codebase

Follow the established integration-test patterns already used across Iresiphi's test suite:

- SQLite adapter and placement tests (testing a new adapter end-to-end through the public `validate_bound` / `explain_bound` / `ExecutionContext::run` seam, including CSV-vs-adapter output parity and adversarial/corrupted file handling).
- XLSX adapter tests (testing binding settings validation, sheet/range/header placement, numeric quantization, and decompressed-size/cell limits).
- Parallel ordering, cancellation, and limit tests (testing single-thread vs. multi-thread determinism with forced small-part splitting, cooperative cancellation mid-read, and exact `RESOURCE_LIMIT` diagnostics).
- Evidence, bundle, and `inspect` tests (testing `problems`/`full`/`full_compact` evidence parity, bundle directory verification, and `diagnostic_values` redaction).
- Python and Node parity tests (verifying identical results, hashes, and diagnostics across Rust, Python, and TypeScript).

## Out of Scope

- Cloud or remote OCR APIs (AWS Textract, Azure Document Intelligence, Google Document AI) and any implicit runtime downloading of OCR model weights.
- Vision-Language Models (VLMs), LLM-based extraction, or unconfigured heuristic "magic invoice parser" models without explicit declarative binding rules.
- Handwritten text recognition, cursive script recognition, or arbitrary camera-photo dewarping beyond standard document orientation/deskew handling.
- GPU/hardware-accelerator backends (CUDA, Metal, Vulkan, DirectML) in the initial release; initial execution targets deterministic pure-Rust CPU inference.
- Bundling pre-trained OCR model weights inside the Rust crate, PyPI wheels, or npm packages.
- Encrypted or password-protected PDFs and DRM/access-control bypasses (fail clearly with a structured diagnostic).
- PDF authoring, annotation, redaction, or writing PDFs as an output sink.
- Remote execution pushdown or transfer optimizations for PDF sources.

## Further Notes

- Grounded in the primary-source technical survey recorded in the repository's PDF and pure-Rust OCR research note (covering `hayro`, `tract`, `rten`, PaddleOCR ONNX, `pdf-inspector`, `pdfplumber`, `docling-core`, PDFium, MuPDF, and cloud IDP provenance schemas).
- **Recommended delivery slicing for follow-up implementation tickets:**
  1. Pure-Rust PDF native-text + geometry interpreter (`hayro-interpret` device), canonical rotated `CropBox` coordinate normalization, spatial mode (`words`/`lines`/`blocks`), `Limits`, cancellation, `inspect`, and record-level `SourceReference` (working immediately with `ocr: "never"`).
  2. Pure-Rust rasterization (`hayro::render`), internal `OcrEngine` trait, hybrid page/bitmap/`ToUnicode`/`3 Tr` classifier, offline model admission + SHA-256 provenance, and `Apache-2.0` PaddleOCR ONNX inference backend running single-threaded intra-op inside ordered page workers.
  3. Structured extraction (`document` header zones/anchors + `pdfplumber`-style axis-independent `table` grids + multi-page continuation), shared parsed-PDF snapshots across sources, and multi-region per-field bounding-box provenance in evidence and bundles.
  4. Python and Node/TypeScript binding exposure, parity fixtures, and end-to-end invoice-reconciliation benchmarks (ms/page, peak RSS, and accuracy vs. CSV/JSON baseline).
