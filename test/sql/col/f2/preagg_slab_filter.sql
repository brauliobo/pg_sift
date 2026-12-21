-- Regression: filtered aggregate residual zone sampling on a sift_table with
-- an unpromoted L0 micro-slab (both alongside promoted parts and L0-only).
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE t_slab_filter (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    ts date NOT NULL,
    val double precision
) USING sift_table WITH (autovacuum_enabled = off);

INSERT INTO t_slab_filter
SELECT i, 1 + (i % 5), DATE '2025-01-01' + (i % 60), 10.0 + (i % 50)
FROM generate_series(1, 2000) i;
VACUUM (FREEZE, ANALYZE) t_slab_filter;

CREATE INDEX t_slab_filter_pa ON t_slab_filter
    USING sift_preagg (k1, date_trunc('month', ts::timestamp))
    WITH (measures = 'avg(val), count(distinct id), buckets(val, 20.0, 40.0)',
          granularity = 'granule', refresh = 'manual');

-- Unpromoted L0 micro-slab alongside promoted parts.
INSERT INTO t_slab_filter VALUES (2001, 1, DATE '2025-01-15', 25.5);

CREATE OR REPLACE FUNCTION pg_temp.check_slab_filter_parity(tbl regclass) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
    diff_cnt bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    EXECUTE format($q$
        CREATE TEMP TABLE _on ON COMMIT DROP AS
        SELECT k1,
               date_trunc('month', ts::timestamp) AS mo,
               count(*) AS cnt,
               count(DISTINCT id) AS cid,
               count(DISTINCT id) FILTER (WHERE val < 20.0) AS b0,
               count(DISTINCT id) FILTER (WHERE val >= 20.0 AND val < 40.0) AS b1,
               round(sum(val)::numeric, 4) AS sv
        FROM %s
        GROUP BY 1, 2
    $q$, tbl);

    SET LOCAL sift.enable_agg = off;
    EXECUTE format($q$
        CREATE TEMP TABLE _off ON COMMIT DROP AS
        SELECT k1,
               date_trunc('month', ts::timestamp) AS mo,
               count(*) AS cnt,
               count(DISTINCT id) AS cid,
               count(DISTINCT id) FILTER (WHERE val < 20.0) AS b0,
               count(DISTINCT id) FILTER (WHERE val >= 20.0 AND val < 40.0) AS b1,
               round(sum(val)::numeric, 4) AS sv
        FROM %s
        GROUP BY 1, 2
    $q$, tbl);

    RESET sift.enable_agg;
    SELECT count(*) INTO diff_cnt FROM (
        (TABLE _on EXCEPT ALL TABLE _off)
        UNION ALL
        (TABLE _off EXCEPT ALL TABLE _on)
    ) d;
    DROP TABLE _on, _off;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'slab filter parity mismatch on %: % rows', tbl, diff_cnt;
    END IF;
    RETURN 'ok';
END $$;

SELECT pg_temp.check_slab_filter_parity('t_slab_filter');

-- L0-only table (no promoted parts yet).
CREATE TABLE t_slab_only (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    ts date NOT NULL,
    val double precision
) USING sift_table WITH (autovacuum_enabled = off);

CREATE INDEX t_slab_only_pa ON t_slab_only
    USING sift_preagg (k1, date_trunc('month', ts::timestamp))
    WITH (measures = 'avg(val), count(distinct id), buckets(val, 20.0, 40.0)',
          granularity = 'granule', refresh = 'manual');

INSERT INTO t_slab_only VALUES
    (1, 1, DATE '2025-01-10', 15.0),
    (2, 1, DATE '2025-01-15', 25.5),
    (3, 2, DATE '2025-02-05', 42.0);

SELECT pg_temp.check_slab_filter_parity('t_slab_only');

DROP TABLE t_slab_only CASCADE;
DROP TABLE t_slab_filter CASCADE;
DROP EXTENSION pg_sift;
