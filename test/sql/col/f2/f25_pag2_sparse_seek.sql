-- Format 2.5 Bit 55 (SIFT_F25_PAG2_SEEK): PAG2 v9 sparse-entity seek directory,
-- 64-cell micro-blocks, and 64-bit lead-key Bloom filter on SEC_PREAGG.
-- Verifies:
--   1. Sparse-entity preagg emits PAG2 v9 and publishes capability bit 55 with sift.check = 0.
--   2. Exact bidirectional EXCEPT ALL parity vs native PostgreSQL on scattered IN,
--      single-point, and empty-match queries.
--   3. Scattered 10-entity IN prunes micro-blocks and answers directly from stored preagg
--      within 1.5x shared blocks of the contiguous 10-entity control query.
--   4. Format 2.3 session stays PAG2 v8 without bit 55 and remains 100% readable/valid.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE FUNCTION pg_temp.meta_caps(regclass, OUT major int, OUT minor int, OUT compat int8, OUT ro_compat int8)
RETURNS record AS 'pg_sift', 'sift_test_f2_meta_caps' LANGUAGE C STRICT;

CREATE SCHEMA f25_seek;
SET search_path = f25_seek, public;

CREATE TABLE t_fact (
    id      bigint NOT NULL,
    ent_id  int    NOT NULL,
    dt      date   NOT NULL,
    c1      int    NOT NULL,
    doc     jsonb  NOT NULL
);

INSERT INTO t_fact
SELECT
    g,
    1 + ((g - 1) % 500),
    DATE '2025-01-01' + ((g - 1) / 500),
    (g % 4),
    jsonb_build_object(
        'm', jsonb_build_object(
            'k1', ((g % 10) + 1),
            'k2', (((g + 3) % 10) + 1),
            'k3', (((g + 7) % 10) + 1),
            'k4', (((g + 11) % 10) + 1)
        )
    )
FROM generate_series(1, 60000) g; -- 60,000 rows across 500 entities to populate multiple PAG2 v9 micro-blocks per granule
VACUUM (FREEZE, ANALYZE) t_fact;

CREATE INDEX idx_col ON t_fact USING sift_col (id, ent_id, dt, c1, doc)
    WITH (key_order = 'dt, ent_id', paths = 'doc.m.* float8', preagg = 'off');

CREATE INDEX idx_pa_v9 ON t_fact USING sift_preagg (ent_id, date_trunc('month', dt::timestamp), c1)
    WITH (
        unnest = 'doc.m.*',
        granularity = 'granule',
        refresh = 'manual',
        measures = 'avg(value), count(value), count(distinct id)'
    );

-- 1. Verify PAG2 v9 wire version, capability bit 55, and sift.check = 0
SELECT p.version,
       (c.compat & (1::int8 << 46)) <> 0 AS b46_soa,
       (c.compat & (1::int8 << 47)) <> 0 AS b47_cmp,
       (c.compat & (1::int8 << 55)) <> 0 AS b55_seek,
       p.total_blocks > 500 AS micro_blocked,
       (SELECT count(*) FROM sift.check('idx_pa_v9', true)) AS check_errs
FROM pg_temp.meta_caps('idx_pa_v9') c,
     (SELECT max(version) AS version, sum(total_blocks) AS total_blocks
      FROM sift._test_f2_preagg_soa_info('idx_pa_v9')) p;

-- 2. Bidirectional EXCEPT ALL parity on scattered 10-entity, single-point, and empty queries
CREATE TEMP TABLE res_sift_scat AS
SELECT e.key, count(e.value::float8) AS cnt, round(avg(e.value::float8)::numeric, 6) AS avg_v, count(DISTINCT id) AS d_id
FROM t_fact CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
WHERE ent_id IN (1, 51, 101, 151, 201, 251, 301, 351, 401, 451)
  AND dt >= DATE '2025-01-01' AND dt < DATE '2025-05-01'
GROUP BY e.key;

CREATE TEMP TABLE res_sift_pt AS
SELECT e.key, count(e.value::float8) AS cnt, round(avg(e.value::float8)::numeric, 6) AS avg_v, count(DISTINCT id) AS d_id
FROM t_fact CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
WHERE ent_id = 251
  AND dt >= DATE '2025-01-01' AND dt < DATE '2025-05-01'
GROUP BY e.key;

CREATE TEMP TABLE res_sift_miss AS
SELECT e.key, count(e.value::float8) AS cnt
FROM t_fact CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
WHERE ent_id IN (501, 502, 503)
  AND dt >= DATE '2025-01-01' AND dt < DATE '2025-05-01'
GROUP BY e.key;

SET sift.enable_agg = off;
SET sift.enable_scan = off;

CREATE TEMP TABLE res_pg_scat AS
SELECT e.key, count(e.value::float8) AS cnt, round(avg(e.value::float8)::numeric, 6) AS avg_v, count(DISTINCT id) AS d_id
FROM t_fact CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
WHERE ent_id IN (1, 51, 101, 151, 201, 251, 301, 351, 401, 451)
  AND dt >= DATE '2025-01-01' AND dt < DATE '2025-05-01'
GROUP BY e.key;

CREATE TEMP TABLE res_pg_pt AS
SELECT e.key, count(e.value::float8) AS cnt, round(avg(e.value::float8)::numeric, 6) AS avg_v, count(DISTINCT id) AS d_id
FROM t_fact CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
WHERE ent_id = 251
  AND dt >= DATE '2025-01-01' AND dt < DATE '2025-05-01'
GROUP BY e.key;

RESET sift.enable_agg;
RESET sift.enable_scan;

SELECT (SELECT count(*) FROM (TABLE res_sift_scat EXCEPT ALL TABLE res_pg_scat) t) AS scat_d1,
       (SELECT count(*) FROM (TABLE res_pg_scat EXCEPT ALL TABLE res_sift_scat) t) AS scat_d2,
       (SELECT count(*) FROM (TABLE res_sift_pt EXCEPT ALL TABLE res_pg_pt) t) AS pt_d1,
       (SELECT count(*) FROM (TABLE res_pg_pt EXCEPT ALL TABLE res_sift_pt) t) AS pt_d2,
       (SELECT count(*) FROM res_sift_miss) AS miss_rows;

-- 3. Deterministic work-counter check: contiguous vs scattered 10-entity IN + micro-block pruning
DO $$
DECLARE
    p_c    jsonb;
    p_s    jsonb;
    dc_c   jsonb;
    dc_s   jsonb;
    c_dir  int;
    c_res  int;
    s_dir  int;
    s_res  int;
    c_blks int;
    s_blks int;
    b_read bigint;
    b_pruned bigint;
BEGIN
    PERFORM e.key, count(e.value::float8)
    FROM t_fact CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
    WHERE ent_id IN (1,2,3,4,5,6,7,8,9,10) AND dt >= DATE '2025-01-01' AND dt < DATE '2025-05-01'
    GROUP BY e.key;

    EXECUTE $q$
        EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)
        SELECT e.key, count(e.value::float8), avg(e.value::float8), count(DISTINCT id)
        FROM t_fact CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
        WHERE ent_id IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
          AND dt >= DATE '2025-01-01' AND dt < DATE '2025-05-01'
        GROUP BY e.key
    $q$ INTO p_c;

    PERFORM sift._test_f2_preagg_soa_stats(true);
    EXECUTE $q$
        EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)
        SELECT e.key, count(e.value::float8), avg(e.value::float8), count(DISTINCT id)
        FROM t_fact CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
        WHERE ent_id IN (1, 51, 101, 151, 201, 251, 301, 351, 401, 451)
          AND dt >= DATE '2025-01-01' AND dt < DATE '2025-05-01'
        GROUP BY e.key
    $q$ INTO p_s;
    SELECT blocks_read, blocks_pruned INTO b_read, b_pruned
    FROM sift._test_f2_preagg_soa_stats(false);

    dc_c := coalesce(p_c->0->'Plan'->'Sift'->'Derived Coverage', p_c->0->'Plan'->'Plans'->0->'Sift'->'Derived Coverage');
    dc_s := coalesce(p_s->0->'Plan'->'Sift'->'Derived Coverage', p_s->0->'Plan'->'Plans'->0->'Sift'->'Derived Coverage');
    c_dir := coalesce((dc_c->>'Direct Granules')::int, 0);
    c_res := coalesce((dc_c->>'Residual Granules')::int, 0);
    s_dir := coalesce((dc_s->>'Direct Granules')::int, 0);
    s_res := coalesce((dc_s->>'Residual Granules')::int, 0);
    c_blks := coalesce((p_c->0->'Plan'->>'Shared Hit Blocks')::int, 0) + coalesce((p_c->0->'Plan'->>'Shared Read Blocks')::int, 0);
    s_blks := coalesce((p_s->0->'Plan'->>'Shared Hit Blocks')::int, 0) + coalesce((p_s->0->'Plan'->>'Shared Read Blocks')::int, 0);

    IF c_dir < 25 OR s_dir < 25 OR s_res > c_res + 2 OR s_blks > (c_blks * 3) / 2 THEN
        RAISE EXCEPTION 'WORK COUNTER FAIL: c_dir=% c_res=% c_blks=% s_dir=% s_res=% s_blks=%',
            c_dir, c_res, c_blks, s_dir, s_res, s_blks;
    END IF;
    IF b_pruned <= b_read THEN
        RAISE EXCEPTION 'PRUNE FAIL: expected blocks_pruned (%) > blocks_read (%)', b_pruned, b_read;
    END IF;
END $$;

-- 4. Format 2.3 rolling-upgrade compatibility: stays PAG2 v8 without bit 55
SET sift.format_version = '2.3';
CREATE INDEX idx_pa_v8 ON t_fact USING sift_preagg (ent_id, date_trunc('month', dt::timestamp), c1)
    WITH (
        unnest = 'doc.m.*',
        granularity = 'granule',
        refresh = 'manual',
        measures = 'avg(value), count(value), count(distinct id)'
    );
RESET sift.format_version;

SELECT p.version,
       (c.compat & (1::int8 << 46)) <> 0 AS b46_soa,
       (c.compat & (1::int8 << 55)) <> 0 AS b55_seek,
       (SELECT count(*) FROM sift.check('idx_pa_v8', true)) AS check_errs
FROM pg_temp.meta_caps('idx_pa_v8') c,
     (SELECT max(version) AS version FROM sift._test_f2_preagg_soa_info('idx_pa_v8')) p;

DROP TABLE res_sift_scat, res_sift_pt, res_sift_miss, res_pg_scat, res_pg_pt;
DROP SCHEMA f25_seek CASCADE;
RESET search_path;
DROP EXTENSION pg_sift_test, pg_sift;
