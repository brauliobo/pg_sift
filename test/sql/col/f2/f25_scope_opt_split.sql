-- Format 2.5 Bit 56 (SIFT_F25_SCOPE_OPT_SPLIT):
--   1. SCT2 opt-split + OptStream v2 separated opt-stream directory (SEC_SCOPE_OPT_DIR, 0x0424)
--      with <= 64 KiB opt payload sub-chunks (100% scope_hot eligible) and bit 56 set.
--   2. Persistent O(delta) SEC_SCOPE_DELTA_JOURNAL (0x0426) on small multi-partition refreshes
--      (wal_bytes <= 16384, size_grow <= 16384, idx_blks_delta <= 4x scope_blocks).
--   3. Second small refresh merges into delta journal; touching an already-journaled key
--      compacts cleanly back into SCT2 opt-split base.
--   4. Backward compatibility: Format 2.3 (OptStream v1 / SCT2 v5) reads and lazily upgrades.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE f25_maps (
    ent_id bigint NOT NULL,
    k1     bigint NOT NULL,
    PRIMARY KEY (ent_id, k1)
);

CREATE TABLE f25_facts (
    id     bigint PRIMARY KEY,
    ent_id bigint NOT NULL,
    dt     date   NOT NULL,
    c1     int    NOT NULL,
    c2     double precision NOT NULL,
    c3     text   NOT NULL,
    c4     text   NOT NULL,
    doc    jsonb  NOT NULL
);

INSERT INTO f25_maps SELECT k, k FROM generate_series(1, 400) k;

INSERT INTO f25_facts
SELECT
    (k * 100 + m * 10 + r)::bigint,
    k::bigint,
    DATE '2025-01-01' + ((m - 1) * 31 + r),
    (k + r) % 10,
    ((k + m + r) % 10)::double precision,
    'x' || ((k + r) % 8),
    'y' || ((k + m) % 8),
    jsonb_build_object('m', jsonb_build_object(
        'm1', (5 + (r % 5))::numeric,
        'm2', (6 + (m % 4))::numeric,
        'm3', (4 + ((k + r) % 6))::numeric,
        'm4', (3 + ((k + m) % 7))::numeric
    ))
FROM generate_series(1, 400) k,
     generate_series(1, 6) m,
     generate_series(1, 4) r;
VACUUM (FREEZE, ANALYZE) f25_facts, f25_maps;

SET maintenance_work_mem = '1MB';
CREATE INDEX f25_col ON f25_facts USING sift_col (id, ent_id, dt, c1, c2, c3, c4, doc)
    WITH (key_order = 'ent_id, dt', preagg = 'off', track_changes = 'ctid', paths = 'doc.m.* float8');
RESET maintenance_work_mem;

CREATE INDEX f25_scope ON f25_facts USING sift_scope (ent_id, dt)
    WITH (base = 'f25_col', pairs = 'f25_maps(ent_id, k1)',
          dims = 'c1, c3, c4',
          measures = 'c1, c2, doc.m.*: [6.0, 8.0]',
          refresh = 'manual');

-- 1. Capability bit 56 (SIFT_F25_SCOPE_OPT_SPLIT) is set on SCT2 opt-split scope summary
SELECT (compat_flags & (1::bigint << 56)) <> 0 AS has_bit56
FROM sift._test_f2_meta_caps('f25_scope');

SELECT count(*) AS init_check_errs FROM sift.check('f25_scope', true);

-- 2. Small 2-row multi-partition UPDATE -> O(delta) SEC_SCOPE_DELTA_JOURNAL refresh
CREATE TEMP TABLE f25_m (
    nparts          int,
    data_bytes_pre  bigint,
    size_bytes_pre  bigint,
    size_bytes_post bigint,
    scope_blocks    bigint,
    idx_blks_before bigint,
    idx_blks_after  bigint,
    wal_bytes       bigint
);

INSERT INTO f25_m (nparts, data_bytes_pre, size_bytes_pre, scope_blocks)
SELECT (SELECT partitions FROM sift.status('f25_col')),
       data_bytes,
       size_bytes,
       pg_relation_size('f25_scope') / 8192
FROM sift.status('f25_scope');

UPDATE f25_facts SET c2 = c2 + 1.5 WHERE id IN (111, 35011);
VACUUM (INDEX_CLEANUP ON) f25_facts;
SELECT status FROM sift.maintain('f25_col');

SELECT pg_stat_force_next_flush() \g /dev/null
UPDATE f25_m SET idx_blks_before = (
    SELECT idx_blks_hit + idx_blks_read
    FROM pg_statio_user_indexes
    WHERE indexrelname = 'f25_scope'
);

DO $$
DECLARE
    lsn_before pg_lsn;
    lsn_after  pg_lsn;
BEGIN
    lsn_before := pg_current_wal_insert_lsn();
    PERFORM * FROM sift.maintain('f25_scope');
    lsn_after := pg_current_wal_insert_lsn();
    UPDATE f25_m SET wal_bytes = pg_wal_lsn_diff(lsn_after, lsn_before);
END $$;

SELECT pg_stat_force_next_flush() \g /dev/null
UPDATE f25_m SET
    idx_blks_after  = (
        SELECT idx_blks_hit + idx_blks_read
        FROM pg_statio_user_indexes
        WHERE indexrelname = 'f25_scope'
    ),
    size_bytes_post = (SELECT size_bytes FROM sift.status('f25_scope'));

SELECT
    nparts >= 2 AS multi_part,
    data_bytes_pre > 65536 AS over_64k,
    wal_bytes <= 16384 AS wal_ok,
    (size_bytes_post - size_bytes_pre) <= 16384 AS size_ok,
    (idx_blks_after - idx_blks_before) <= scope_blocks * 4 AS blks_ok
FROM f25_m;

SELECT count(*) AS dj1_check_errs FROM sift.check('f25_scope', true);

-- Parity after 1st delta journal refresh
CREATE TEMP TABLE f25_sift1 AS
SELECT m.k1, f.c1, f.c3, count(*) AS cnt, round(sum(f.c2)::numeric, 6) AS sc2
FROM f25_facts f
JOIN f25_maps m ON m.ent_id = f.ent_id
WHERE m.k1 IN (1, 10, 200, 350, 360)
GROUP BY m.k1, f.c1, f.c3;

SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE f25_pg1 AS
SELECT m.k1, f.c1, f.c3, count(*) AS cnt, round(sum(f.c2)::numeric, 6) AS sc2
FROM f25_facts f
JOIN f25_maps m ON m.ent_id = f.ent_id
WHERE m.k1 IN (1, 10, 200, 350, 360)
GROUP BY m.k1, f.c1, f.c3;
RESET sift.enable_agg;
RESET sift.enable_scan;

SELECT (SELECT count(*) FROM (TABLE f25_sift1 EXCEPT ALL TABLE f25_pg1) t) +
       (SELECT count(*) FROM (TABLE f25_pg1 EXCEPT ALL TABLE f25_sift1) t) AS dj1_parity_diffs;

-- 3. Second small refresh on 2 other keys merges into delta journal
UPDATE f25_facts SET c2 = c2 + 2.5 WHERE id IN (1011, 36011);
VACUUM (INDEX_CLEANUP ON) f25_facts;
SELECT status FROM sift.maintain('f25_col');
SELECT status FROM sift.maintain('f25_scope');
SELECT count(*) AS dj2_check_errs FROM sift.check('f25_scope', true);

-- Third refresh touching an already-journaled key (k1=1) compacts cleanly back into SCT2 opt-split base
UPDATE f25_facts SET c2 = c2 + 3.0 WHERE id = 111;
VACUUM (INDEX_CLEANUP ON) f25_facts;
SELECT status FROM sift.maintain('f25_col');
SELECT status FROM sift.maintain('f25_scope');
SELECT count(*) AS compact_check_errs FROM sift.check('f25_scope', true);

CREATE TEMP TABLE f25_sift2 AS
SELECT m.k1, f.c1, f.c3, count(*) AS cnt, round(sum(f.c2)::numeric, 6) AS sc2
FROM f25_facts f
JOIN f25_maps m ON m.ent_id = f.ent_id
WHERE m.k1 IN (1, 10, 200, 350, 360)
GROUP BY m.k1, f.c1, f.c3;

SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE f25_pg2 AS
SELECT m.k1, f.c1, f.c3, count(*) AS cnt, round(sum(f.c2)::numeric, 6) AS sc2
FROM f25_facts f
JOIN f25_maps m ON m.ent_id = f.ent_id
WHERE m.k1 IN (1, 10, 200, 350, 360)
GROUP BY m.k1, f.c1, f.c3;
RESET sift.enable_agg;
RESET sift.enable_scan;

SELECT (SELECT count(*) FROM (TABLE f25_sift2 EXCEPT ALL TABLE f25_pg2) t) +
       (SELECT count(*) FROM (TABLE f25_pg2 EXCEPT ALL TABLE f25_sift2) t) AS compact_parity_diffs;

-- 4. 1-row INSERT growing base partition count + introducing a new dim dict value
--    must update v3 part_dir and dict when opened from SEC_SCOPE_DELTA_JOURNAL
INSERT INTO f25_facts VALUES (
    9999999, 1, DATE '2025-07-15', 3, 7.5, 'x_new', 'y1',
    '{"m":{"m1":7,"m2":8,"m3":5,"m4":6}}'::jsonb
);
SELECT status FROM sift.maintain('f25_col');
SELECT status FROM sift.maintain('f25_scope');
SELECT count(*) AS dj_ins_check_errs FROM sift.check('f25_scope', true);

CREATE TEMP TABLE f25_sift3 AS
SELECT c1, c3, count(*) AS cnt, round(sum(c2)::numeric, 6) AS sc2
FROM f25_facts f
WHERE f.ent_id IN (SELECT ent_id FROM f25_maps WHERE k1 = 1)
GROUP BY c1, c3;

SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE f25_pg3 AS
SELECT c1, c3, count(*) AS cnt, round(sum(c2)::numeric, 6) AS sc2
FROM f25_facts f
WHERE f.ent_id IN (SELECT ent_id FROM f25_maps WHERE k1 = 1)
GROUP BY c1, c3;
RESET sift.enable_agg;
RESET sift.enable_scan;

SELECT (SELECT count(*) FROM (TABLE f25_sift3 EXCEPT ALL TABLE f25_pg3) t) +
       (SELECT count(*) FROM (TABLE f25_pg3 EXCEPT ALL TABLE f25_sift3) t) AS dj_ins_parity_diffs;

-- 5. Format 2.5 minor upgrade check (2.4 -> 2.5 in-place)
SELECT sift._test_f2_upgrade_format('f25_scope', 5, 0) AS upgraded_25;
SELECT major || '.' || minor AS fmt_after_upgrade FROM sift.index_format('f25_scope');
SELECT count(*) AS f25_check_errs FROM sift.check('f25_scope', true);

-- 6. Single-key Stored summary over OptStream v2 stays low-I/O and cover_semi stops early
CREATE TABLE f25_cover (ent_id bigint NOT NULL);
INSERT INTO f25_cover
SELECT 1::bigint
UNION ALL
SELECT 10000 + g FROM generate_series(1, 2000) g;
VACUUM (FREEZE, ANALYZE) f25_cover;

CREATE FUNCTION pg_temp.f25_scope_check(q text)
RETURNS TABLE(src text, blks bigint, child_rows bigint) LANGUAGE plpgsql AS $$
DECLARE
    p jsonb;
    node jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO p;
    node := p->0->'Plan';
    src := node->>'Scope Source';
    blks := COALESCE((node->>'Shared Hit Blocks')::bigint, 0)
          + COALESCE((node->>'Shared Read Blocks')::bigint, 0);
    child_rows := COALESCE((
        SELECT max((c->>'Actual Rows')::numeric::bigint)
        FROM jsonb_array_elements(COALESCE(node->'Plans', '[]'::jsonb)) c
        WHERE (c->>'Actual Loops')::numeric > 0
    ), 0);
    RETURN NEXT;
END $$;

SELECT src, blks <= 48 AS blks_ok
FROM pg_temp.f25_scope_check($q$
    SELECT count(*), sum(c2)
    FROM f25_facts f
    WHERE f.ent_id IN (SELECT ent_id FROM f25_maps WHERE k1 = 10)
      AND f.dt >= DATE '2025-01-01' AND f.dt < DATE '2025-07-01'
      AND f.c1 = 1
$q$);

SELECT src, child_rows > 0 AND child_rows < 100 AS cover_early_stop
FROM pg_temp.f25_scope_check($q$
    SELECT count(*), sum(c2)
    FROM f25_facts f
    WHERE f.ent_id IN (SELECT ent_id FROM f25_maps WHERE k1 = 1)
      AND f.ent_id IN (SELECT ent_id FROM (SELECT ent_id FROM f25_cover OFFSET 0) c)
$q$);

DROP TABLE f25_cover, f25_facts, f25_maps CASCADE;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift CASCADE;
