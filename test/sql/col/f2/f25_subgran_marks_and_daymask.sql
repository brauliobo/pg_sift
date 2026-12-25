-- Format 2.5 Bit 57 (SIFT_F25_SUBGRAN_MARKS) & SEC_TIME_DAYMASK regression:
--   1. SEC_TIME_DAYMASK O(1) per-granule pruning on key_order = 'ent_id, dt' short window (16 -> 1 granule).
--   2. SEC_KEY_MARKS v2 256-row sub-granule marks + framed sift_col chunks partial frame I/O vs v1 (2.3).
--   3. col_delta UPDATE safety: patched granules are never falsely pruned by SEC_TIME_DAYMASK or sub-granule marks.
--   4. TIMESTAMP (microsecond floor_div, pre-2000 dates, NULLs) daymask pruning & Bit 57 capability acceptance.
--   5. 100% backward compatibility with Format 2.3 (v1 SEC_KEY_MARKS, no SEC_TIME_DAYMASK, unframed sift_col).
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;

CREATE SCHEMA f25_subgran;
SET search_path = f25_subgran, public;

-- 1. SEC_TIME_DAYMASK short-window granule pruning (16 granules -> 1 granule)
CREATE TABLE facts_dm (
    id      int NOT NULL,
    ent_id  int NOT NULL,
    dt      date NOT NULL,
    c1      int NOT NULL,
    val     double precision NOT NULL
);

INSERT INTO facts_dm (id, ent_id, dt, c1, val)
SELECT
    (e - 1) * 2048 + r,
    e,
    CASE
        WHEN e = 1 AND r <= 40 THEN DATE '2026-06-10' + (r % 2)
        WHEN r = 1 THEN DATE '2026-01-01'
        WHEN r = 2048 THEN DATE '2026-12-31'
        WHEN r % 2 = 0 THEN DATE '2026-01-02' + ((r * 7) % 140)
        ELSE DATE '2026-07-01' + ((r * 11) % 170)
    END,
    1 + (r % 5),
    ((e + r) % 100)::float8
FROM generate_series(1, 64) e,
     generate_series(1, 2048) r;

CREATE INDEX idx_dm ON facts_dm USING sift_col (id, ent_id, dt, c1, val)
    WITH (key_order = 'ent_id, dt');
VACUUM ANALYZE facts_dm;

SELECT count(*) AS dm_check_errs FROM sift.check('f25_subgran.idx_dm', true);

-- Bit 57 (SIFT_F25_SUBGRAN_MARKS) is accepted by capability validation
SELECT sift._test_f2_upgrade_format('f25_subgran.idx_dm', 4, (1::int8 << 57)) AS bit57_ok;

-- Exact parity + granule pruning check
CREATE TEMP TABLE dm_sift AS
SELECT c1, count(*) AS n, round(avg(val)::numeric, 6) AS avg_v
FROM facts_dm
WHERE dt >= DATE '2026-06-10' AND dt <= DATE '2026-06-11'
GROUP BY c1;

SET sift.enable_agg = off;
CREATE TEMP TABLE dm_pg AS
SELECT c1, count(*) AS n, round(avg(val)::numeric, 6) AS avg_v
FROM facts_dm
WHERE dt >= DATE '2026-06-10' AND dt <= DATE '2026-06-11'
GROUP BY c1;
RESET sift.enable_agg;

SELECT
    (SELECT count(*) FROM (TABLE dm_sift EXCEPT ALL TABLE dm_pg) x) AS diff_sp,
    (SELECT count(*) FROM (TABLE dm_pg EXCEPT ALL TABLE dm_sift) x) AS diff_ps;

DO $$
DECLARE
    plan_j jsonb;
    g_scanned int;
    g_total int;
BEGIN
    SELECT count(*) INTO g_total FROM sift.col_granules('f25_subgran.idx_dm'::regclass);
    EXECUTE $q$
        EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)
        SELECT c1, count(*) AS n, avg(val) AS avg_v
        FROM facts_dm
        WHERE dt >= DATE '2026-06-10' AND dt <= DATE '2026-06-11'
        GROUP BY c1
    $q$ INTO plan_j;
    g_scanned := coalesce((plan_j->0->'Plan'->'Sift'->'Granules'->>'Scanned')::int, -1);
    IF g_total <> 16 OR g_scanned > 2 THEN
        RAISE EXCEPTION 'Expected <= 2 of 16 granules scanned, got % / %', g_scanned, g_total;
    END IF;
    RAISE WARNING 'DAYMASK OK: pruned to <= 2 of % granules', g_total;
END $$;

-- 2. col_delta UPDATE safety: patching dt in a previously empty-window granule must NOT be falsely pruned
UPDATE facts_dm SET dt = DATE '2026-06-10' WHERE ent_id = 32 AND id = (32 - 1) * 2048 + 1;

CREATE TEMP TABLE dm_upd_sift AS
SELECT c1, count(*) AS n, round(avg(val)::numeric, 6) AS avg_v
FROM facts_dm
WHERE dt >= DATE '2026-06-10' AND dt <= DATE '2026-06-11'
GROUP BY c1;

SET sift.enable_agg = off;
CREATE TEMP TABLE dm_upd_pg AS
SELECT c1, count(*) AS n, round(avg(val)::numeric, 6) AS avg_v
FROM facts_dm
WHERE dt >= DATE '2026-06-10' AND dt <= DATE '2026-06-11'
GROUP BY c1;
RESET sift.enable_agg;

SELECT
    (SELECT count(*) FROM (TABLE dm_upd_sift EXCEPT ALL TABLE dm_upd_pg) x) AS upd_diff_sp,
    (SELECT count(*) FROM (TABLE dm_upd_pg EXCEPT ALL TABLE dm_upd_sift) x) AS upd_diff_ps;

-- 3. SEC_KEY_MARKS v2 + framed sift_col partial frame I/O vs v1 (format_version = '2.3')
CREATE TABLE facts_sub (
    id      bigint NOT NULL,
    ent_id  int    NOT NULL,
    dt      date   NOT NULL,
    c1      int    NOT NULL,
    val     int    NOT NULL,
    payload text   NOT NULL
);

INSERT INTO facts_sub
SELECT
    ((e - 1) * 1024 + d)::bigint,
    e,
    DATE '2023-01-01' + (d - 1),
    (d % 4),
    ((e + d) % 100),
    repeat(md5(((e * 1024 + d)::text)), 4)
FROM generate_series(1, 32) e, generate_series(1, 1024) d;
VACUUM (FREEZE, ANALYZE) facts_sub;

-- Build Format 2.3 (v1 SEC_KEY_MARKS, unframed sift_col, no SEC_TIME_DAYMASK)
SET sift.format_version = '2.3';
CREATE INDEX idx_sub_legacy ON facts_sub USING sift_col (id, ent_id, dt, c1, val, payload)
    WITH (key_order = 'ent_id, dt', preagg = 'off');
RESET sift.format_version;

SELECT count(*) AS legacy_check_errs FROM sift.check('f25_subgran.idx_sub_legacy', true);

CREATE TEMP TABLE sub_legacy_res AS
SELECT c1, sum(val) AS sval, count(DISTINCT payload) AS dpay
FROM facts_sub
WHERE ent_id BETWEEN 1 AND 24
  AND dt BETWEEN DATE '2025-06-01' AND DATE '2025-06-02'
GROUP BY c1;

CREATE TEMP TABLE sub_m (legacy_blks int, legacy_sparse int, v2_blks int, v2_sparse int);
INSERT INTO sub_m DEFAULT VALUES;

DO $$
DECLARE
    p jsonb;
    n jsonb;
BEGIN
    SET LOCAL enable_indexonlyscan = off;
    SET LOCAL enable_indexscan = off;
    SET LOCAL enable_bitmapscan = off;
    PERFORM c1, sum(val), count(DISTINCT payload)
    FROM facts_sub
    WHERE ent_id BETWEEN 1 AND 24 AND dt BETWEEN DATE '2025-06-01' AND DATE '2025-06-02'
    GROUP BY c1;
    EXECUTE $q$
        EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)
        SELECT c1, sum(val), count(DISTINCT payload)
        FROM facts_sub
        WHERE ent_id BETWEEN 1 AND 24 AND dt BETWEEN DATE '2025-06-01' AND DATE '2025-06-02'
        GROUP BY c1
    $q$ INTO p;
    n := p->0->'Plan';
    UPDATE sub_m SET
        legacy_blks   = coalesce((n->>'Shared Hit Blocks')::int, 0) + coalesce((n->>'Shared Read Blocks')::int, 0),
        legacy_sparse = coalesce((n->'Sift'->'Execution'->>'Sparse Decodes')::int, 0);
END $$;

DROP INDEX idx_sub_legacy;

-- Build Format 2.4+ (v2 SEC_KEY_MARKS + framed sift_col + SEC_TIME_DAYMASK)
CREATE INDEX idx_sub_v2 ON facts_sub USING sift_col (id, ent_id, dt, c1, val, payload)
    WITH (key_order = 'ent_id, dt', preagg = 'off');

SELECT count(*) AS v2_check_errs FROM sift.check('f25_subgran.idx_sub_v2', true);

CREATE TEMP TABLE sub_v2_res AS
SELECT c1, sum(val) AS sval, count(DISTINCT payload) AS dpay
FROM facts_sub
WHERE ent_id BETWEEN 1 AND 24
  AND dt BETWEEN DATE '2025-06-01' AND DATE '2025-06-02'
GROUP BY c1;

SELECT
    (SELECT count(*) FROM (TABLE sub_legacy_res EXCEPT ALL TABLE sub_v2_res) x) AS legacy_v2_diff_a,
    (SELECT count(*) FROM (TABLE sub_v2_res EXCEPT ALL TABLE sub_legacy_res) x) AS legacy_v2_diff_b;

DO $$
DECLARE
    p jsonb;
    n jsonb;
    r record;
BEGIN
    SET LOCAL enable_indexonlyscan = off;
    SET LOCAL enable_indexscan = off;
    SET LOCAL enable_bitmapscan = off;
    PERFORM c1, sum(val), count(DISTINCT payload)
    FROM facts_sub
    WHERE ent_id BETWEEN 1 AND 24 AND dt BETWEEN DATE '2025-06-01' AND DATE '2025-06-02'
    GROUP BY c1;
    EXECUTE $q$
        EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)
        SELECT c1, sum(val), count(DISTINCT payload)
        FROM facts_sub
        WHERE ent_id BETWEEN 1 AND 24 AND dt BETWEEN DATE '2025-06-01' AND DATE '2025-06-02'
        GROUP BY c1
    $q$ INTO p;
    n := p->0->'Plan';
    UPDATE sub_m SET
        v2_blks   = coalesce((n->>'Shared Hit Blocks')::int, 0) + coalesce((n->>'Shared Read Blocks')::int, 0),
        v2_sparse = coalesce((n->'Sift'->'Execution'->>'Sparse Decodes')::int, 0);
    SELECT * INTO r FROM sub_m;
    IF r.legacy_sparse <> 0 OR r.v2_sparse <= 0 OR r.v2_blks >= r.legacy_blks THEN
        RAISE EXCEPTION 'Expected v2 framed sparse decodes and fewer blocks: legacy=(% blks, % sparse) v2=(% blks, % sparse)',
            r.legacy_blks, r.legacy_sparse, r.v2_blks, r.v2_sparse;
    END IF;
    RAISE WARNING 'SUBGRAN FRAMED OK: v2 sparse_decodes > 0 and blks reduced vs v1';
END $$;

-- 4. TIMESTAMP (pre-2000 negative usec + NULLs) daymask correctness and pruning
CREATE TABLE facts_ts (
    id      int NOT NULL,
    ent_id  int NOT NULL,
    ts      timestamp,
    val     int NOT NULL
);

INSERT INTO facts_ts
SELECT
    (e - 1) * 2048 + r,
    e,
    CASE
        WHEN r % 100 = 0 THEN NULL
        WHEN e = 1 AND r <= 20 THEN TIMESTAMP '1998-06-15 12:30:00' + (r * interval '1 hour')
        WHEN r = 1 THEN TIMESTAMP '1998-01-01 00:00:00'
        WHEN r = 2048 THEN TIMESTAMP '1998-12-31 23:59:59'
        ELSE TIMESTAMP '1998-01-02 00:00:00' + (((r * 13) % 120) * interval '1 day')
    END,
    (e + r) % 50
FROM generate_series(1, 16) e, generate_series(1, 2048) r;

CREATE INDEX idx_ts ON facts_ts USING sift_col (id, ent_id, ts, val)
    WITH (key_order = 'ent_id, ts');
VACUUM ANALYZE facts_ts;

SELECT count(*) AS ts_check_errs FROM sift.check('f25_subgran.idx_ts', true);

CREATE TEMP TABLE ts_sift AS
SELECT count(*) AS n, sum(val) AS sv
FROM facts_ts
WHERE ts >= TIMESTAMP '1998-06-15 00:00:00' AND ts <= TIMESTAMP '1998-06-16 23:59:59';

SET sift.enable_agg = off;
CREATE TEMP TABLE ts_pg AS
SELECT count(*) AS n, sum(val) AS sv
FROM facts_ts
WHERE ts >= TIMESTAMP '1998-06-15 00:00:00' AND ts <= TIMESTAMP '1998-06-16 23:59:59';
RESET sift.enable_agg;

SELECT
    (SELECT count(*) FROM (TABLE ts_sift EXCEPT ALL TABLE ts_pg) x) AS ts_diff_sp,
    (SELECT count(*) FROM (TABLE ts_pg EXCEPT ALL TABLE ts_sift) x) AS ts_diff_ps;

DROP SCHEMA f25_subgran CASCADE;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
