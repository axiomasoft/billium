DO $$
DECLARE snapshot_unique text;
BEGIN
    SELECT constraint_name.conname INTO STRICT snapshot_unique
    FROM pg_constraint constraint_name
    WHERE constraint_name.conrelid = '__SCHEMA__.billium_schedule_usage_correction'::regclass
      AND constraint_name.contype = 'u'
      AND EXISTS (
          SELECT FROM pg_attribute column_name
          WHERE column_name.attrelid = constraint_name.conrelid
            AND column_name.attnum = ANY(constraint_name.conkey)
            AND column_name.attname = 'snapshot_ref'
      );
    EXECUTE format('ALTER TABLE __SCHEMA__.billium_schedule_usage_correction DROP CONSTRAINT %I', snapshot_unique);
END $$;

CREATE UNIQUE INDEX billium_correction_predecessor
    ON __SCHEMA__.billium_schedule_usage_correction
    (tenant_id, installation_ref, seller_ref, environment, occurrence_ref,
     (body::jsonb->>'predecessorBasisRef'));

ALTER TABLE __SCHEMA__.billium_receivable_correction
    ADD COLUMN part integer NOT NULL DEFAULT 0 CHECK (part >= 0),
    DROP CONSTRAINT billium_receivable_correction_pkey,
    ADD PRIMARY KEY (receipt_id, part);
GRANT INSERT (part) ON __SCHEMA__.billium_receivable_correction TO billium_app;
