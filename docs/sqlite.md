# SQLite sources

A source can be a table in a SQLite database file. The recipe does not change: the adapter is named in the binding.

## Binding a table

```python
import iresiphi as rsp

bindings = {
    "orders": rsp.sqlite("/data/sales.db", table="orders"),
    "customers": rsp.csv("/data/customers.csv"),
}
```

In TypeScript, write `rsp.sqlite('/data/sales.db', {table: 'orders'})`. With the low-level dictionary builders, write `iresiphi.build.binding("/data/sales.db", "sqlite", table="orders")`.

`settings.table` names one ordinary table, matched exactly. Views, virtual tables, `WITHOUT ROWID` tables and SQL text are rejected with `INVALID_BINDING`. A field's `path` is its column name. A missing column fails with `INVALID_PROJECTION`, and bound validation finds it without reading a record.

The run reads the file once, under the same read roots and byte limits as any other source, and holds one image of it in memory. Every connection of the run queries that image read-only and in place, so SQLite keeps no copy of its own. The fingerprint in the manifest is therefore the fingerprint of exactly what the query saw. A file that is not a database fails with `INVALID_SQLITE`. So does a database in WAL mode, which SQLite cannot open from a copy; switch it to a rollback journal first.

Bindings using `sqlite` with byte-for-byte equal declared path spellings share one immutable in-memory image. Every binding is independently admitted against its settings and read policy. The bytes are read, fingerprinted and charged to `input_bytes` once. Each manifest source reports the file's full `bytes_read`, the common fingerprint, and the other source IDs in `shared_read`.

Each record's reference location is `rowid:<n>`, and records are read in ascending rowid order.

## How a table is read

SQLite opens the database and says where the table starts in the file and which columns it has. The run then reads the records out of the pages of the file itself, on all threads, [by column](preview.md#support-and-deferral-matrix). This is much faster than a query, which gives one record after another.

SQLite reads the table with a query instead when:

- the table has a generated column, or the database is not in UTF-8;
- a record has a negative rowid, or lacks a column that was added later with a default other than null;
- a value that a field reads is a float or a blob, a whole number in a column that SQLite converts to floats, or of a type that the field does not accept;
- anything in the file is damaged.

Each table in a shared SQLite file is read independently, so a fallback to SQLite queries applies only to the table that needed it. The records, values and errors are the same either way.

A generated column can make a value far longer than the file. SQLite may make none, also on the way to a shorter one, that is longer than the file or `limits.field_bytes`, whichever is larger, by more than 1 MiB. The run then stops with `RESOURCE_LIMIT`.

## Types

SQLite stores each value with its own storage class, whatever the column was declared as. The reader converts by that class and never through a float.

| Declared type | Accepted storage |
| --- | --- |
| `int64` | INTEGER |
| `boolean` | INTEGER 0 or 1 |
| `string` | TEXT |
| `date` | TEXT as `YYYY-MM-DD` |
| `timestamp` | TEXT as RFC 3339 (or offset-free timestamp with `timezone` in the binding) |
| `decimal` | TEXT holding a decimal number, or INTEGER |

REAL is never accepted, including for `decimal`: a float has no exact decimal value. Store amounts as text or as integers. NULL is null for a nullable field and `NULL_REQUIRED` otherwise. Anything else is `INVALID_VALUE`. Failures are counted across the whole scan and reported with record references.

## Placement

SQLite reads whole tables into the local executor and declares no filter pushdown or key transfers. Source placement (`placement` and `transfers`) applies to remote database bindings such as PostgreSQL; see the [preview guide](preview.md#postgresql-sources) and [snowflake.md](snowflake.md).
