-- Capability #5: Single-Buffer-Check manifest & derived-ledger planning cache.
-- Repeated planning of queries against facts_col + derived indexes must stay O(1)
-- in planning buffer hits on warm cache and invalidate immediately on DML.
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
       DATE '2025-01-01' + (g % 90),
       CASE g % 3 WHEN 0 THEN 'alpha' WHEN 1 THEN 'beta' ELSE 'gamma' END,
       (g * 7) % 100,
       NULL
FROM generate_series(1, 4096) g;

CREATE INDEX facts_col ON facts USING sift_col (tenant_id, event_date, kind, value_num, deleted_at)
    WHERE deleted_at IS NULL;
CREATE INDEX facts_preagg ON facts USING sift_preagg (tenant_id, event_date) INCLUDE (value_num)
    WITH (measures = 'count(*), sum(value_num)', granularity = 'granule', base = 'facts_col')
    WHERE deleted_at IS NULL;
CREATE INDEX facts_proj ON facts USING sift_proj (tenant_id, kind) INCLUDE (value_num)
    WITH (base = 'facts_col')
    WHERE deleted_at IS NULL;
ANALYZE facts;

CREATE OR REPLACE FUNCTION pg_temp.plan_shared_hits(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'EXPLAIN (BUFFERS, FORMAT JSON) ' || q INTO j;
    RETURN COALESCE((j->0->'Planning'->>'Shared Hit Blocks')::bigint, 0);
END $$;

-- Warm up relcache & planning cache on query 1, then measure warm query 2
SELECT pg_temp.plan_shared_hits(
    'SELECT tenant_id, count(*), sum(value_num) FROM facts WHERE deleted_at IS NULL GROUP BY 1'
) >= 0 AS warmup_ok;

SELECT pg_temp.plan_shared_hits(
    'SELECT tenant_id, count(*), sum(value_num) FROM facts WHERE deleted_at IS NULL GROUP BY 1'
) <= 32 AS warm_plan_hits_bounded;

-- DML invalidation: insert new rows and verify immediate visibility + parity
INSERT INTO facts VALUES (99999, 1, DATE '2025-02-15', 'alpha', 500, NULL);

SET sift.enable_agg = on;
SELECT sum(value_num) AS after_insert_sift FROM facts WHERE deleted_at IS NULL AND tenant_id = 1;
SET sift.enable_agg = off;
SELECT sum(value_num) AS after_insert_pg FROM facts WHERE deleted_at IS NULL AND tenant_id = 1;
