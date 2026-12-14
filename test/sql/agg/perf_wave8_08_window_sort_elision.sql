-- Capability #8: Pre-ordered output & WindowAgg sort elision.
-- Emitting Sift Aggregate tuples directly in WindowAgg partition/order sequence
-- elides redundant Sort nodes while preserving 100% parity.
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TEMP TABLE facts (
    id          int4 NOT NULL,
    tenant_id   int4 NOT NULL,
    event_date  date NOT NULL,
    kind        text NOT NULL,
    value_num   int4 NOT NULL,
    deleted_at  timestamptz
);

INSERT INTO facts
SELECT g,
       (g % 8) + 1,
       DATE '2025-01-01' + (g % 180),
       CASE g % 4 WHEN 0 THEN 'alpha' WHEN 1 THEN 'beta' WHEN 2 THEN 'gamma' ELSE 'delta' END,
       (g * 11) % 100,
       NULL
FROM generate_series(1, 4096) g;

CREATE INDEX facts_col ON facts USING sift_col (tenant_id, event_date, kind, value_num)
    WHERE deleted_at IS NULL;
ANALYZE facts;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    d int;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'CREATE TEMP TABLE _s ON COMMIT DROP AS ' || q;
    EXECUTE 'SET LOCAL sift.enable_agg = off';
    EXECUTE 'CREATE TEMP TABLE _p ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO d FROM (
        (SELECT * FROM _s EXCEPT ALL SELECT * FROM _p)
        UNION ALL
        (SELECT * FROM _p EXCEPT ALL SELECT * FROM _s)
    ) x;
    RETURN CASE WHEN d = 0 THEN 'OK' ELSE 'DIFF(' || d || ')' END;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.plan_json(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
    RETURN j::text;
END $$;

-- 8a. WindowAgg (LAG over PARTITION BY kind ORDER BY month) on top of Sift Aggregate
SELECT pg_temp.check_parity($$
    WITH grouped AS (
        SELECT kind,
               date_trunc('month', event_date)::date AS m,
               count(*) AS cnt,
               sum(value_num) AS total
        FROM facts
        WHERE deleted_at IS NULL
        GROUP BY 1, 2
    )
    SELECT kind,
           m,
           cnt,
           total,
           lag(total) OVER (PARTITION BY kind ORDER BY m) AS prev_total,
           total - lag(total) OVER (PARTITION BY kind ORDER BY m) AS delta_total
    FROM grouped
    ORDER BY kind, m
$$) AS window_lag_parity;

-- 8b. Plan check: WindowAgg over Sift Aggregate should elide both PG Sort and Sift Sort
SELECT (p ~ 'Sift.*Aggregate') AS uses_sift_agg,
       (p ~ 'WindowAgg') AS has_window,
       NOT (p ~ '"Node Type": "Sort"') AS no_pg_sort_node,
       NOT (p ~ 'Sift Sort') AS no_sift_sort_node
FROM (
    SELECT pg_temp.plan_json($$
        WITH grouped AS (
            SELECT kind,
                   date_trunc('month', event_date)::date AS m,
                   count(*) AS cnt,
                   sum(value_num) AS total
            FROM facts
            WHERE deleted_at IS NULL
            GROUP BY 1, 2
        )
        SELECT kind,
               m,
               cnt,
               total,
               lag(total) OVER (PARTITION BY kind ORDER BY m) AS prev_total
        FROM grouped
        ORDER BY kind, m
    $$) AS p
) q;
