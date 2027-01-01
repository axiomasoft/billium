-- Invoices whose write-offs exceed the open debt. Releases before the capacity check could
-- record them. Run under the seller's scope; columns: account, invoice, open minor, written off.
SELECT i.billing_account_ref, i.invoice_ref, d.open_minor, w.written_off
FROM billium_invoice i
CROSS JOIN LATERAL (
    SELECT i.total_minor - i.credited_minor - i.allocated_minor AS open_minor
) d
CROSS JOIN LATERAL (
    SELECT coalesce(sum(CASE c.kind WHEN 'write_off.recorded.v1' THEN 1 ELSE -1 END
                        * (c.evidence::jsonb->>'amount_minor')::numeric), 0)::bigint AS written_off
    FROM billium_receivable_correction c
    WHERE c.invoice_id = i.id AND c.kind IN ('write_off.recorded.v1', 'write_off.reversed.v1')
) w
WHERE w.written_off > d.open_minor
ORDER BY i.billing_account_ref, i.invoice_ref
