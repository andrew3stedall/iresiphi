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

Use the object's exact spelling. Snowflake stores unquoted identifiers in uppercase. Project flat fields and declare source identity so the source can read in a stable order. The adapter accepts text, boolean, date and fixed-point types. It transfers typed Arrow batches and converts fixed-point numbers and dates without passing through floating point. SQL nulls remain nulls. It reads the projection with a single SELECT and applies the run's row and byte limits. Source evidence includes a digest of the projected records.

The optional adapter currently supports unencrypted PEM private keys and the account, user, warehouse and role settings. Use a Snowflake role with SELECT on the table. The Rust connector reads the profile at runtime. Keep the profile and key outside saved recipes.

Run the live example with `python examples/snowflake_customer_month.py --connection PROFILE --native-config PATH`. The verification creates a uniquely named transient database for synthetic rows and removes it at the end. Its role needs permission to create that database. It compares the six customer/month output rows and allocation evidence against the local fixture.
