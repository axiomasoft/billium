SET LOCAL search_path = pg_catalog, pg_temp;

-- Aggregate capture filters usage facts by eventAt under FORCE RLS, where the
-- non-leakproof jsonb extraction cannot be used as an index condition. A strict
-- UTC ISO-8601 parser exposes eventAt as a plain immutable timestamptz column.
CREATE FUNCTION __SCHEMA__.billium_parse_utc_iso8601(raw text) RETURNS timestamptz
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT CASE
        WHEN raw ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]{1,6})?Z$'
        THEN pg_catalog.timezone('UTC', pg_catalog.rtrim(raw, 'Z')::timestamp)
    END
$$;
REVOKE ALL ON FUNCTION __SCHEMA__.billium_parse_utc_iso8601(text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION __SCHEMA__.billium_parse_utc_iso8601(text) TO billium_app;

ALTER TABLE __SCHEMA__.billium_usage_fact
    ADD COLUMN event_at timestamptz
        GENERATED ALWAYS AS (__SCHEMA__.billium_parse_utc_iso8601(body::jsonb->>'eventAt')) STORED;
CREATE INDEX billium_usage_fact_metric_window_idx ON __SCHEMA__.billium_usage_fact
    (tenant_id, installation_ref, seller_ref, environment, metric_ref, metric_version, event_at, source, fact_id, revision DESC);
