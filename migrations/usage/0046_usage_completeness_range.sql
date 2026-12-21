SET LOCAL search_path = pg_catalog, pg_temp;

-- Aggregate capture filters completeness evidence by microsecond range under
-- FORCE RLS, where non-leakproof jsonb extraction cannot be an index condition.
-- Stored generated columns expose both bounds as plain bigint columns.
ALTER TABLE __SCHEMA__.billium_usage_source_completeness
    ADD COLUMN range_start_micros bigint GENERATED ALWAYS AS (
        CASE WHEN (body::jsonb->>'rangeStartMicros') COLLATE "C" ~ '^-?[0-9]{1,19}$' THEN
            CASE WHEN (body::jsonb->>'rangeStartMicros')::numeric
                      BETWEEN -9223372036854775808 AND 9223372036854775807
                 THEN (body::jsonb->>'rangeStartMicros')::bigint END
        END
    ) STORED,
    ADD COLUMN range_end_micros bigint GENERATED ALWAYS AS (
        CASE WHEN (body::jsonb->>'rangeEndMicros') COLLATE "C" ~ '^-?[0-9]{1,19}$' THEN
            CASE WHEN (body::jsonb->>'rangeEndMicros')::numeric
                      BETWEEN -9223372036854775808 AND 9223372036854775807
                 THEN (body::jsonb->>'rangeEndMicros')::bigint END
        END
    ) STORED;
CREATE INDEX billium_usage_completeness_range_idx ON __SCHEMA__.billium_usage_source_completeness
    (tenant_id, installation_ref, seller_ref, environment, source_ref, range_start_micros, range_end_micros);
