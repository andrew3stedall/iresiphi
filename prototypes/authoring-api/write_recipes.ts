/** PROTOTYPE: write the TypeScript drafts' recipes where check.py can read them. */
import { mkdirSync, writeFileSync } from 'node:fs';
const directory = process.argv[2]!;
mkdirSync(directory, { recursive: true });
for (const name of ['invoice_review', 'customer_month', 'nested_invoices', 'supplier_summary'])
  writeFileSync(`${directory}/${name}.json`, JSON.stringify((await import(`./${name}.ts`)).recipe));
