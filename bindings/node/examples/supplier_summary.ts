/** Grouping and filters, on the invoice review's lines. */
import * as rsp from '@iresiphi/node';
import { review, supplierA } from './invoice_review';

const lines = review('a_review', supplierA);
const resolved = rsp.status(lines).equals('matched');
const billed = lines.billed.sum();
const billedResolved = lines.billed.sum({ where: resolved });

export const recipe = rsp.recipe('Supplier summary', [
  lines,
  rsp.output('a_by_invoice', {
    oneRowPer: [lines.supplier, lines.invoice],
    columns: {
      line_count: rsp.count(lines),
      unresolved_count: rsp.count(lines, { where: resolved.not() }),
      billed,
      billed_resolved: billedResolved,
      variance: billedResolved.minus(lines.expected.sum({ where: resolved })),
    },
    filter: billed.moreThan(100),
  }),
]);
