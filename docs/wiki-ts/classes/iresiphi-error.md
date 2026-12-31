# `IresiphiError`

[Home](../README.md) · [Classes](README.md) · **`IresiphiError`**

Structured error class thrown by all `@iresiphi/node` runtime, validation, binding, policy, execution, cancellation, and handle-lifecycle failures.

- **Base class**: `Error`
- **`error.name`**: `'IresiphiError'`

Programmatic callers and agents should inspect **`error.code`**, **`error.phase`**, and **`error.record`** (the stable contract) rather than parsing `error.message`.

---

## Properties

| Property | Type | Description |
| --- | --- | --- |
| `name` | `string` | Always `'IresiphiError'`. |
| `message` | `string` | Formatted human summary: `` `${code} [${phase}] ${subject}: ${record.message}` ``, plus optional `\nFound: ...` (up to 3 values when `policy.diagnostic_values: true`), `\nHow to fix: ${remediation}`, `\nOr loosen the check: ${loosens}` and up to 20 of the `others`. |
| `code` | `readonly string` | Stable machine-readable error code (e.g. `'MISSING_BINDING'`, `'POLICY_DENIED'`, `'HANDLE_CLOSED'`, `'CANCELLED'`, `'OUTPUT_WRITTEN'`, `'RESOURCE_LIMIT'`). |
| `phase` | `readonly string` | Lifecycle phase where the error arose (`'validation'`, `'binding'`, `'policy'`, `'execution'`, `'node'`, `'cancellation'`, etc.). |
| `others` | `readonly Diagnostic[]` | Records of the further faults in the same recipe. See [Several mistakes at once](#several-mistakes-at-once). |
| `record` | `readonly Diagnostic` | Complete Rust diagnostic record (`code`, `phase`, `message`, `severity`, `subject`, `context`, `check`, `remediation`, `loosens`, `others`, `affected_outputs`, `affected_count`, `count_status`, `samples`, `samples_truncated`, `values`, `report_id`). `affected_outputs`: Every output that depends on the declaration the diagnostic names: through its anchor, stacked outputs, the fields and totals it reads, the lookups those depend on, and a population's recipients and period source. It lists outputs that could be affected, worked out from the recipe; `affected_count` says how many records were. |
| `report` | `readonly Run \| undefined` | Owning [`Run`](run.md) handle for failed or cancelled runs, carrying `manifest` and `diagnostics`. `undefined` for pre-run errors. **Always close `error.report?.close()`.** |
| `report_id` | `readonly string \| null` | `report.runId` when `report` is present, otherwise `null`. |

Note: Structured fields (`code`, `phase`, `record`, `report`, `report_id`, etc.) are defined as non-enumerable properties on the error instance so `console.error(err)` prints the formatted `message` cleanly without dumping duplicate JSON fields.

---

## Example

```ts
import * as rsp from '@iresiphi/node';

try {
  const result = await rsp.run(recipe, files);
  try {
    console.log(result.status);
  } finally {
    result.close();
  }
} catch (err) {
  if (err instanceof rsp.IresiphiError) {
    console.error('code:', err.code, 'phase:', err.phase);
    console.error('fix:', err.record.remediation, 'loosens:', err.record.loosens);
    for (const extra of err.others) console.error('also:', extra.code, extra.message);
    if (err.report) {
      try {
        console.error('runId:', err.report.runId, 'status:', err.report.status);
        console.error('diagnostics:', err.report.diagnostics.length);
      } finally {
        err.report.close();
      }
    }
  } else {
    throw err;
  }
}
```

---

## Several mistakes at once

A recipe is checked as a whole, so one error lists every mistake found in it. The first is the error itself, and `error.others` has the records of the rest.

- What relies on a declaration with a fault is not checked. The errors that would follow from that fault are therefore not listed, and correcting it can bring up a mistake that it hid.
- A name that is not declared is listed once, with the other places that use it.
- `remediation` says how to correct a fault. `loosens` says how to accept it instead, where there is a way, such as raising a limit. That corrects nothing, so whoever reviews the recipe or policy should see it.

---

## Common Error Codes

| Category | Codes | Typical Cause |
| --- | --- | --- |
| **Portability & Recipe** | `NON_PORTABLE`, `INVALID_RECIPE`, `DUPLICATE_ID`, `DUPLICATE_JSON_KEY`, `MISSING_REFERENCE`, `FORWARD_REFERENCE`, `DEPENDENCY_CYCLE`, `INVALID_GROUPING`, `INVALID_WINDOW`, `INVALID_TIERS`, `UNSUPPORTED_VERSION`, `UNSUPPORTED_OPERATION`, `UNDECLARED_CAPABILITY` | Fractional JS `number` or callback in document/bindings/policy, unknown field, duplicate JSON key, cycle, invalid grouping/window/tiers, or missing capability. |
| **Types & Expressions** | `TYPE_MISMATCH`, `INVALID_PATH`, `GRAIN_VIOLATION`, `INVALID_CAST`, `INVALID_EXPRESSION`, `EXPRESSION_DEPTH`, `INVALID_REGEX`, `TEXT_TOO_LONG`, `DATE_OUT_OF_RANGE`, `PRECISION_OVERFLOW`, `ARITHMETIC_OVERFLOW`, `DIVISION_BY_ZERO`, `CONTEXT_NOT_CONSTANT` | Type mismatch, summing a repeated lookup/outer value, nesting deeper than 18 expression nodes, invalid regex, string/date bounds, exceeding 38 decimal digits, or dividing by zero. |
| **Data & Source Integrity** | `INVALID_VALUE`, `INVALID_DECIMAL`, `INVALID_DATE`, `INVALID_TIMESTAMP`, `INVALID_TIMEZONE`, `NULL_REQUIRED`, `NULL_IDENTITY`, `DUPLICATE_IDENTITY`, `DUPLICATE_BUSINESS_KEY`, `INVALID_INTERVAL`, `INVALID_PROJECTION`, `INVALID_CSV`, `INVALID_JSON`, `INVALID_XLSX`, `INVALID_PDF`, `INVALID_SQLITE`, `XLSX_CELL_ERROR`, `XLSX_MERGED_CELL`, `FORMULA_CACHE_MISSING`, `FORMULA_CACHE_UNCERTAIN`, `XLSX_QUANTIZATION_REQUIRED` | Corrupt input data, invalid/WAL SQLite database or one with an unfinished write, missing/duplicate identity, business-key duplicate (`unique`), bad date/timestamp interval, or uncached/stale XLSX formula. |
| **Lookups & Details** | `CARDINALITY_VIOLATION`, `LOOKUP_AMBIGUOUS`, `LOOKUP_DUPLICATE_CANDIDATES`, `LOOKUP_UNMATCHED`, `ORPHAN_DETAIL`, `DETAIL_MULTIPLE_PARENTS`, `IMPOSSIBLE_STATUS` | Strict lookup failure, ambiguous candidates, detail parent mismatch, or a warning that `_status` is compared with a word the rows never have. |
| **Populations & Allocations** | `INVALID_POPULATION`, `INVALID_PERIOD`, `INVALID_ALLOCATION`, `ALLOCATION_NULL_WEIGHT`, `ALLOCATION_NEGATIVE_WEIGHT`, `ALLOCATION_ZERO_WEIGHT`, `ALLOCATION_NO_RECIPIENTS`, `ALLOCATION_MISSING_QUANTITY`, `ALLOCATION_CONSERVATION` | Invalid period key/boundaries, missing/negative/zero weights, or conservation failure. |
| **Access, Runtime & Handles** | `INVALID_ARGUMENT`, `MISSING_BINDING`, `UNKNOWN_SOURCE`, `INVALID_BINDING`, `INVALID_BUNDLE_FORMAT`, `UNSUPPORTED_ADAPTER`, `INVALID_POLICY`, `POLICY_DENIED`, `PLACEMENT_INFEASIBLE`, `SOURCE_ACCESS`, `SOURCE_CHANGED`, `RESOURCE_LIMIT`, `UNKNOWN_OUTPUT`, `OUTPUT_WRITTEN`, `HANDLE_CLOSED`, `CANCELLED` | Missing file (`SOURCE_ACCESS`), path outside policy roots or via symlink (`POLICY_DENIED`), `require_source` placement cannot be satisfied (`PLACEMENT_INFEASIBLE`), invalid bundle format (`INVALID_BUNDLE_FORMAT`), budget exceeded (`RESOURCE_LIMIT`), reading rows from a bundle run (`OUTPUT_WRITTEN`), closed handle (`HANDLE_CLOSED`), or `AbortSignal` cancellation (`CANCELLED`). |

---

## Edge Cases & Gotchas

- **Always close `error.report`**: When a run fails or is cancelled via `AbortSignal`, `error.report` is an open [`Run`](run.md) handle. Close it in a `finally` block (`error.report?.close()`).
- **No raw data values by default**: Unless `policy.diagnostic_values` is `true`, `record.values` is absent and error messages never expose source file paths or raw data values.
- **Authoring-time errors are `TypeError`**: Mistakes caught while building `record`, `source`, `Expr`, `output`, or `recipe` (before Rust validation) throw standard JS `TypeError`, not `IresiphiError`.
- **`save()` filesystem errors**: `recipe.save(path)` uses `fs.writeFileSync(..., {flag: 'wx'})`, so an existing file throws Node's `Error` with `code === 'EEXIST'`, not `IresiphiError`.

---

## See Also

- [`Run`](run.md). Inspecting `error.report`.
- [`Policy`](../types/README.md#policy-and-policyoptions). Setting `diagnostic_values: true` and `limits`.
- [`rsp.run()`](../functions/README.md#run). `AbortSignal` cancellation behavior.
