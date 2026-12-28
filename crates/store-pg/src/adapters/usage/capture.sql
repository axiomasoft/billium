SELECT
    ARRAY(SELECT e.body FROM billium_usage_source_completeness e
          WHERE e.source_ref=ANY($1)
            AND e.range_start_micros < $4
            AND e.range_end_micros > $5
          ORDER BY e.source_ref, e.evidence_seq),
    ARRAY(SELECT DISTINCT ON (f.source,f.fact_id) f.body FROM billium_usage_fact f
          WHERE f.metric_ref=$2 AND f.metric_version=$3
            AND f.event_at < $6::text::timestamptz
            AND ($7 OR f.event_at >= $8::text::timestamptz)
          ORDER BY f.source,f.fact_id,f.revision DESC)
