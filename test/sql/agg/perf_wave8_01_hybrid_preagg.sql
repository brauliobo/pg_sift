-- Capability #1: Hybrid interior/boundary sift_preagg execution.
-- Full-month interior spans read sift_preagg; partial leading/trailing boundary
-- dates scan raw sift_col granules and merge with 100% parity.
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
       DATE '2025-01-01' + (g % 120),
       CASE g % 3 WHEN 0 THEN 'alpha' WHEN 1 THEN 'beta' ELSE 'gamma' END,
       (g * 17) % 100,
       CASE WHEN g % 40 = 0 THEN TIMESTAMPTZ '2025-05-01 00:00:00+00' ELSE NULL END
FROM generate_series(1, 4096) g;

CREATE INDEX facts_col ON facts USING sift_col (tenant_id, event_date, kind, value_num, deleted_at)
    WHERE deleted_at IS NULL;
CREATE INDEX facts_preagg ON facts USING sift_preagg (tenant_id, event_date) INCLUDE (value_num)
    WITH (measures = 'count(*), sum(value_num)', granularity = 'granule', base = 'facts_col')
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
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN j::text;
END $$;

-- 1a. Aligned full-month range (baseline preagg hit)
SELECT pg_temp.check_parity($$
    SELECT tenant_id, date_trunc('month', event_date::timestamp) AS m, count(*), sum(value_num)
    FROM facts
    WHERE deleted_at IS NULL AND event_date >= DATE '2025-02-01' AND event_date < DATE '2025-04-01'
    GROUP BY 1, 2
    ORDER BY 1, 2
$$) AS aligned_parity;

-- 1b. Partial leading + trailing boundary dates around full interior months
SELECT pg_temp.check_parity($$
    SELECT tenant_id, date_trunc('month', event_date::timestamp) AS m, count(*), sum(value_num)
    FROM facts
    WHERE deleted_at IS NULL AND event_date >= DATE '2025-01-15' AND event_date <= DATE '2025-04-10'
    GROUP BY 1, 2
    ORDER BY 1, 2
$$) AS hybrid_boundary_parity;

-- 1c. Plan check: hybrid boundary query uses Sift Aggregate + Pre-Agg
SELECT (p ~ 'Sift.*Aggregate') AS uses_sift_agg,
       (p ~ 'facts_preagg|Pre-Agg') AS uses_preagg
FROM (
    SELECT pg_temp.plan_json($$
        SELECT tenant_id, date_trunc('month', event_date::timestamp) AS m, count(*), sum(value_num)
        FROM facts
        WHERE deleted_at IS NULL AND event_date >= DATE '2025-01-15' AND event_date <= DATE '2025-04-10'
        GROUP BY 1, 2
    $$) AS p
) q;

-- 1d. Sub-month edge-only range (no full interior month)
SELECT pg_temp.check_parity($$
    SELECT tenant_id, count(*), sum(value_num)
    FROM facts
    WHERE deleted_at IS NULL AND event_date >= DATE '2025-02-05' AND event_date <= DATE '2025-02-20'
    GROUP BY 1
    ORDER BY 1
$$) AS submonth_parity;
