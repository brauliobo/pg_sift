-- Estimated rows for GROUPING SETS / ROLLUP / CUBE must sum per set
-- rather than multiplying the full leaf group cardinality by nsets.
\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';

DROP TABLE IF EXISTS gset_facts CASCADE;

CREATE TABLE gset_facts (
    id   int NOT NULL,
    k1   int NOT NULL,
    dim1 int NOT NULL,
    dim2 int NOT NULL,
    ts   date NOT NULL,
    val  float8 NOT NULL,
    pad  text NOT NULL
);

INSERT INTO gset_facts (id, k1, dim1, dim2, ts, val, pad)
SELECT
    g,
    1 + ((g * 17) % 1000),
    1 + ((g * 3) % 4),
    1 + ((g * 7) % 5),
    DATE '2025-01-01' + ((g - 1) % 365),
    (g % 100)::float8 / 10.0,
    repeat('p', 220)
FROM generate_series(1, 80000) AS g; -- 80k rows span multiple granules so GROUPING SETS row estimate exceeds single-set cap

CREATE INDEX gset_facts_ts_idx ON gset_facts (ts);
CREATE INDEX gset_facts_col ON gset_facts USING sift_col (id, k1, dim1, dim2, ts, val)
WITH (key_order = 'ts, k1');

VACUUM ANALYZE gset_facts;

DO $$
DECLARE
    q_cube text := $q$
        SELECT dim1, dim2, k1, count(*) AS cnt, round(avg(val)::numeric, 6) AS avg_v
        FROM gset_facts
        WHERE ts >= DATE '2025-01-01' AND ts <= DATE '2025-03-31'
        GROUP BY CUBE (dim1, dim2, k1)
        ORDER BY cnt DESC, dim1 NULLS LAST, dim2 NULLS LAST, k1 NULLS LAST
    $q$;
    q_rollup text := $q$
        SELECT dim1, dim2, k1, count(*) AS cnt, round(avg(val)::numeric, 6) AS avg_v
        FROM gset_facts
        WHERE ts >= DATE '2025-01-01' AND ts <= DATE '2025-03-31'
        GROUP BY ROLLUP (dim1, dim2, k1)
        ORDER BY cnt DESC, dim1 NULLS LAST, dim2 NULLS LAST, k1 NULLS LAST
    $q$;
    off_rows jsonb;
    on_rows  jsonb;
    pg_json  jsonb;
    sift_json jsonb;
    pg_cube  numeric;
    sift_cube numeric;
    pg_rollup numeric;
    sift_rollup numeric;
    ver int := current_setting('server_version_num')::int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s LIMIT 50) t', q_rollup) INTO off_rows;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s LIMIT 50) t', q_rollup) INTO on_rows;
    IF off_rows IS DISTINCT FROM on_rows THEN
        RAISE EXCEPTION 'ROLLUP parity mismatch';
    END IF;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s LIMIT 50) t', q_cube) INTO off_rows;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s LIMIT 50) t', q_cube) INTO on_rows;
    IF off_rows IS DISTINCT FROM on_rows THEN
        RAISE EXCEPTION 'CUBE parity mismatch';
    END IF;

    IF ver >= 180000 THEN
        SET LOCAL sift.enable_agg = off;
        SET LOCAL sift.enable_scan = off;
        SET LOCAL sift.enable_col_scan = off;
        EXECUTE 'EXPLAIN (FORMAT JSON) ' || q_cube INTO pg_json;
        pg_cube := (pg_json->0->'Plan'->>'Plan Rows')::numeric;

        EXECUTE 'EXPLAIN (FORMAT JSON) ' || q_rollup INTO pg_json;
        pg_rollup := (pg_json->0->'Plan'->>'Plan Rows')::numeric;

        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_scan = on;
        SET LOCAL sift.enable_col_scan = on;
        SET LOCAL enable_seqscan = off;
        SET LOCAL enable_bitmapscan = off;
        SET LOCAL enable_indexscan = off;

        EXECUTE 'EXPLAIN (FORMAT JSON) ' || q_cube INTO sift_json;
        sift_cube := (sift_json->0->'Plan'->>'Plan Rows')::numeric;

        EXECUTE 'EXPLAIN (FORMAT JSON) ' || q_rollup INTO sift_json;
        sift_rollup := (sift_json->0->'Plan'->>'Plan Rows')::numeric;

        IF position('Sift Aggregate' IN sift_json::text) = 0 THEN
            RAISE EXCEPTION 'ROLLUP did not use Sift Aggregate when forced';
        END IF;

        IF sift_cube > pg_cube * 2.0 OR sift_cube * 2.0 < pg_cube THEN
            RAISE EXCEPTION 'CUBE est rows out of 2x band: sift=% pg=%', sift_cube, pg_cube;
        END IF;

        IF sift_rollup > pg_rollup * 2.0 OR sift_rollup * 2.0 < pg_rollup THEN
            RAISE EXCEPTION 'ROLLUP est rows out of 2x band: sift=% pg=%', sift_rollup, pg_rollup;
        END IF;

        RAISE NOTICE 'CUBE: ratio=%', round(sift_cube / GREATEST(pg_cube, 1), 2);
        RAISE NOTICE 'ROLLUP: ratio=%', round(sift_rollup / GREATEST(pg_rollup, 1), 2);
    END IF;
END;
$$;

DROP TABLE gset_facts;
DROP EXTENSION pg_sift;
