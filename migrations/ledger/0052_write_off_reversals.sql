SET LOCAL search_path = pg_catalog, pg_temp;

-- A payment or credit note on a written-off debt first restores the part it settles.
ALTER TABLE __SCHEMA__.billium_receivable_correction
    DROP CONSTRAINT billium_receivable_correction_check,
    ADD CONSTRAINT billium_receivable_correction_check CHECK (
        CASE WHEN kind='obligation.adjusted.v1' THEN obligation_id IS NOT NULL AND issue_receipt_id IS NULL
             ELSE kind IN ('credit_note.issued.v1','write_off.recorded.v1','write_off.reversed.v1')
                  AND invoice_id IS NOT NULL AND issue_receipt_id IS NOT NULL END);
