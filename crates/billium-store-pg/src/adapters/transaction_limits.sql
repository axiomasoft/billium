-- Bound waits even on advisory locks. Keep tighter operator limits and leave
-- explicit statement budgets alone (e.g. installation maintenance).
pg_catalog.set_config('lock_timeout',
    CASE WHEN pg_catalog.current_setting('lock_timeout')::interval
                   BETWEEN interval '1 millisecond' AND interval '2 seconds'
         THEN pg_catalog.current_setting('lock_timeout') ELSE '2s' END, true),
pg_catalog.set_config('statement_timeout',
    coalesce(nullif(pg_catalog.current_setting('statement_timeout'), '0'), '30s'), true)
