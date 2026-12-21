-- Pull pruning preloads zone-map arrays once per part for pr->zone_tests so
-- OR/range-join zone tests do not re-read SEC_ZONES pages per granule.
--
-- Checks:
--   1. Exact parity (EXCEPT ALL) between Sift ON and Sift OFF.
--   2. Evaluating an 8-window gap-placed range join (0 granules scanned, 100%
--      pruned by pr->zone_tests) stays bounded in shared buffer hits instead of
--      scaling with granules * ranges * predicates.

LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '256MB';

CREATE TABLE facts (
    id          int NOT NULL,
    k1          int NOT NULL,
    ts          date NOT NULL,
    deleted_at  timestamp,
    doc         jsonb NOT NULL
);

-- 245,760 rows = 60 granules (4,096 rows each) with key_order='k1, ts'.
-- Each granule sits in a 10-day band separated by 5-day gaps, so ranges placed
-- inside the gaps sit inside the part [min, max] but prune 100% of granules.
INSERT INTO facts (id, k1, ts, deleted_at, doc)
SELECT
    g,
    1 + ((g - 1) / 4096),
    date '2020-01-01' + (((g - 1) / 4096) * 15 + ((g - 1) % 10)),
    NULL,
    jsonb_build_object('m', jsonb_build_object('a', ((g % 10) + 1)::float8))
FROM generate_series(1, 245760) AS g; -- 245,760 rows fill 30 granules (8192 rows each) so per-granule SEC_ZONES rereads show up

VACUUM ANALYZE facts;

CREATE INDEX facts_col ON facts
USING sift_col (id, k1, ts, deleted_at, doc)
WITH (key_order = 'k1, ts', paths = 'doc.m.* float8');

-- Parity check (non-empty result) between Sift OFF and Sift ON
BEGIN ISOLATION LEVEL REPEATABLE READ;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = off;
SET LOCAL enable_seqscan = off;
SET LOCAL sift.enable_agg = on;
CREATE TEMP TABLE res_on AS
SELECT p.tag, e.k, count(*) AS cnt, min(f.id) AS min_id
FROM facts f
JOIN (VALUES
    ('w1', date '2020-01-02', date '2020-01-03'),
    ('w2', date '2021-01-01', date '2021-01-10'),
    ('w3', date '2022-01-01', date '2022-01-10')
) AS p(tag, d1, d2) ON f.ts >= p.d1 AND f.ts <= p.d2
CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS e(k, v)
WHERE f.deleted_at IS NULL
GROUP BY 1, 2;

SET LOCAL sift.enable_agg = off;
SET LOCAL enable_seqscan = on;
CREATE TEMP TABLE res_off AS
SELECT p.tag, e.k, count(*) AS cnt, min(f.id) AS min_id
FROM facts f
JOIN (VALUES
    ('w1', date '2020-01-02', date '2020-01-03'),
    ('w2', date '2021-01-01', date '2021-01-10'),
    ('w3', date '2022-01-01', date '2022-01-10')
) AS p(tag, d1, d2) ON f.ts >= p.d1 AND f.ts <= p.d2
CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS e(k, v)
WHERE f.deleted_at IS NULL
GROUP BY 1, 2;

DO $$
DECLARE
    diff_cnt int;
BEGIN
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off)
        UNION ALL
        (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'PARITY FAILED: % differing rows', diff_cnt;
    END IF;
    RAISE NOTICE 'PARITY OK';
END $$;
COMMIT;

-- Deterministic buffer-hit check on 2-window vs 8-window gap-placed range joins
-- (0 granules scanned, 100% pruned by pr->zone_tests).
DO $$
DECLARE
    j2       json;
    j8       json;
    hits2    bigint;
    hits8    bigint;
    delta    bigint;
    plan_txt text;
    q2       text := $q2$
        SELECT p.tag, count(*), min(f.id)
        FROM facts f
        JOIN (VALUES
            ('g1', date '2020-01-12', date '2020-01-13'),
            ('g2', date '2022-05-01', date '2022-05-02')
        ) AS p(tag, d1, d2) ON f.ts >= p.d1 AND f.ts <= p.d2
        CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS e(k, v)
        WHERE f.deleted_at IS NULL
        GROUP BY 1
    $q2$;
    q8       text := $q8$
        SELECT p.tag, count(*), min(f.id)
        FROM facts f
        JOIN (VALUES
            ('g1', date '2020-01-12', date '2020-01-13'),
            ('g2', date '2020-01-27', date '2020-01-28'),
            ('g3', date '2020-02-11', date '2020-02-12'),
            ('g4', date '2020-02-26', date '2020-02-27'),
            ('g5', date '2020-03-12', date '2020-03-13'),
            ('g6', date '2020-03-27', date '2020-03-28'),
            ('g7', date '2020-04-11', date '2020-04-12'),
            ('g8', date '2022-05-01', date '2022-05-02')
        ) AS p(tag, d1, d2) ON f.ts >= p.d1 AND f.ts <= p.d2
        CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS e(k, v)
        WHERE f.deleted_at IS NULL
        GROUP BY 1
    $q8$;
BEGIN
    IF current_setting('server_version_num')::int < 180000 THEN
        RAISE NOTICE 'BUFFERS OK (skipped on PG < 18)';
        RETURN;
    END IF;

    SET LOCAL enable_indexscan = off;
    SET LOCAL enable_bitmapscan = off;
    SET LOCAL enable_seqscan = off;
    SET LOCAL sift.enable_agg = on;

    -- Warm up plan/catalog buffers once
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q2 INTO j2;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q8 INTO j8;

    -- Measure deterministically on warm buffers
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q2 INTO j2;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q8 INTO j8;

    plan_txt := j8::text;
    IF position('Sift Aggregate' IN plan_txt) = 0 THEN
        RAISE EXCEPTION 'Expected Custom Scan (Sift Aggregate), got: %', left(plan_txt, 400);
    END IF;

    hits2 := COALESCE((j2->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
           + COALESCE((j2->0->'Plan'->>'Shared Read Blocks')::bigint, 0);
    hits8 := COALESCE((j8->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
           + COALESCE((j8->0->'Plan'->>'Shared Read Blocks')::bigint, 0);
    delta := hits8 - hits2;

    -- With preloaded zone arrays for pr->zone_tests, both queries read the same
    -- single ts zone-map page once per part, so hits8 should be <= 100 and delta <= 16.
    IF hits8 > 100 OR delta > 16 THEN
        RAISE EXCEPTION 'RED: uncached per-granule zone_tests buffer churn (2-win=% hits, 8-win=% hits, delta=%)',
            hits2, hits8, delta;
    END IF;
    RAISE NOTICE 'BUFFERS OK';
END $$;

DROP TABLE facts;
