# Snowflake sources

Build the Rust crate with `--features snowflake` to read a Snowflake table alongside local inputs. The runtime binding names an existing key-pair connection profile in a Snowflake CLI TOML file. Both the TOML file and the referenced private key must be under the run's allowed read roots.

```json
{
  "path": "/absolute/path/to/.snowflake/config.toml",
  "adapter": "snowflake",
  "settings": {
    "profile": "example",
    "database": "ANALYTICS",
    "schema": "PUBLIC",
    "table": "TRANSACTIONS"
  }
}
```

With a Python package built from source with Snowflake support (`uv pip install .` from a checkout; the PyPI wheels have no Snowflake connector), pass the binding to `run`:

```python
import iresiphi as rsp

transactions = rsp.snowflake(
    "/absolute/path/to/.snowflake/config.toml",
    profile="example", database="ANALYTICS", table="TRANSACTIONS",
)
```

The TypeScript helper takes the same runtime values:

```ts
import {snowflake} from '@iresiphi/node';

const transactions = snowflake('/absolute/path/to/.snowflake/config.toml', {
  profile: 'example', database: 'ANALYTICS', table: 'TRANSACTIONS',
});
```

`inspect` describes a bound Snowflake table or view using its declared schema. The report includes column names and supported Iresiphi types, with a schema-only note for row counts and key checks.

Use the object's exact spelling. Snowflake stores unquoted identifiers in uppercase. Project flat fields and declare source identity so the source can read in a stable order. The adapter accepts text, boolean, date, timestamp (`TIMESTAMP_TZ`, `TIMESTAMP_LTZ`, or `TIMESTAMP_NTZ` when `timezone` is set in the binding), and fixed-point types. It transfers typed Arrow batches and converts fixed-point numbers and dates without passing through floating point. SQL nulls remain nulls. It reads the projection with a single SELECT and applies the run's row and byte limits. Source evidence includes a digest of the projected records.

The adapter accepts PEM private keys and the account, user, warehouse and role settings. Set `private_key_passphrase_env` in the profile to name the environment variable for an encrypted key. For OAuth, use `token_env` or `token_file` in the profile. The token file must be under an allowed read root. Use a Snowflake role with SELECT on the table. The Rust connector reads the profile at runtime. Keep the profile and key outside saved recipes.

Run the live example with `python examples/snowflake_customer_month.py --connection PROFILE --native-config PATH`. The verification creates a uniquely named transient database for synthetic rows and removes it at the end. Its role needs permission to create that database. It compares the six customer/month output rows and allocation evidence against the local fixture.

## Customer/month placement

Run the fixture with `--compare-placement --allow-aggregate-transfer` in addition to the native options. It compares the original local recipe with a plan that filters January and February dates and aggregates by buyer and month inside Snowflake. The grouped input includes both gross sales and receipt counts. The local executor still builds all six population members, reads regional targets, and allocates each target over its full eligible partition.

The example adds an undated receipt and a March receipt and checks that both stay outside the January/February sales. It prints the placement, filter timing, and actual number of transferred groups. The aggregate transfer requires explicit permission before the example opens a connection. The plan creates a view over synthetic source rows and leaves customer mappings and targets local. This placement contract is specific to the worked example. General recipe runs read the full Snowflake source projection and apply filters locally (even when `explain` lists a planned eligibility pushdown).

## Native semantic-view comparison

Run the fixture with `--compare-semantic-view` in addition to the native options. It verifies four sales groups from a native semantic view and compares all six customer/month rows with Iresiphi after explicitly building the eligible population and allocating targets in Snowflake SQL. The fixture divides evenly at two decimal places. See the [research note](research/snowflake-semantic-views.md) for what the live run covers.

Snowflake filters run locally even when `explain` reports eligibility pushdown.
