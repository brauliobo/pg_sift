-- Scope refresh with multi-partition base and opt-stream rebinding:
-- 1. Untouched single-part keys must not re-decode L2 cubes into part_contrib.
-- 2. Sequential opt-stream frame reads during >=25% dirty rebind must not thrash
--    a 1-slot opt-stream cache or re-read the EOF footer per frame.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

-- Case 1: 2-partition base, 800 single-part keys x 6 months, 1-row / 1-key delta.
CREATE TABLE srop_mem1 (
    ent_id bigint NOT NULL,
    k1 bigint NOT NULL,
    PRIMARY KEY (ent_id, k1)
) WITH (autovacuum_enabled = false);

CREATE TABLE srop_facts1 (
    id bigint PRIMARY KEY,
    ent_id bigint NOT NULL,
    ts date NOT NULL,
    c1 int NOT NULL,
    c2 double precision NOT NULL,
    t1 text NOT NULL,
    t2 text NOT NULL,
    t3 text NOT NULL,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO srop_mem1 SELECT k, k FROM generate_series(1, 800) k;
INSERT INTO srop_facts1
SELECT (k * 100 + m * 10 + r) AS id,
       k AS ent_id,
       date '2025-01-01' + ((m - 1) * 31 + r) AS ts,
       (k + r) % 10 AS c1,
       ((k + r) % 10)::double precision AS c2,
       'a' || ((k + r) % 5) AS t1,
       'b' || ((k + m) % 5) AS t2,
       'c' || ((m + r) % 5) AS t3,
       jsonb_build_object('m', jsonb_build_object(
           'm1', (5 + (r % 5))::numeric,
           'm2', (6 + (m % 4))::numeric
       )) AS doc
FROM generate_series(1, 800) k,
     generate_series(1, 6) m,
     generate_series(1, 5) r;

VACUUM (FREEZE, ANALYZE) srop_facts1, srop_mem1;

SET maintenance_work_mem = '1MB';
CREATE INDEX srop_col1 ON srop_facts1 USING sift_col (id, ent_id, ts, c1, c2, t1, t2, t3, doc)
    WITH (key_order = 'ent_id,ts', preagg = 'off', track_changes = 'ctid', paths = 'doc.m.* float8');
RESET maintenance_work_mem;

SELECT partitions >= 2 AS multi_part_base FROM sift.status('srop_col1');

CREATE INDEX srop_scope1 ON srop_facts1 USING sift_scope (ent_id, ts)
    WITH (base = 'srop_col1', pairs = 'srop_mem1(ent_id, k1)',
          dims = 'c1, t1, t2, t3',
          measures = 'c1, c2, doc.m.*: [6.0, 8.0]',
          refresh = 'manual');

-- Insert 1 row touching only k1 = 1 (799 untouched single-part keys).
INSERT INTO srop_facts1 VALUES (9999999, 1, date '2025-07-15', 3, 7.5, 'a1', 'b1', 'c1', '{"m":{"m1":7,"m2":8}}'::jsonb);
SELECT * FROM sift.maintain('srop_col1') \g /dev/null

SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_relation_size('srop_scope1') / 8192 AS scope1_blocks,
       idx_blks_hit + idx_blks_read AS idx_blks_before
FROM pg_statio_user_indexes
WHERE indexrelname = 'srop_scope1' \gset

SELECT sift._test_f2_scope_pack_stats(true) \g /dev/null
SELECT sift._test_f2_scope_packed_read_blocks(true) \g /dev/null
SELECT * FROM sift.maintain('srop_scope1') \g /dev/null

SELECT pg_stat_force_next_flush() \g /dev/null
SELECT (idx_blks_hit + idx_blks_read - :idx_blks_before::bigint) <= (:scope1_blocks::bigint * 4) AS f01_reads_bounded,
       (SELECT decompressed_bytes <= 4 * 1024 * 1024 FROM sift._test_f2_scope_pack_stats(false)) AS f01_decomp_bounded
FROM pg_statio_user_indexes
WHERE indexrelname = 'srop_scope1';

SELECT count(*) AS f01_check_problems FROM sift.check('srop_scope1', true);

CREATE TEMP TABLE srop_on1 AS
SELECT k, c1, t1, count(*) AS cnt, sum(c2) AS sc2, min(c2) AS minc2, max(c2) AS maxc2
FROM (VALUES (1::bigint), (500::bigint)) AS ks(k),
LATERAL (
    SELECT f.c1, f.t1, f.c2
    FROM srop_facts1 f
    WHERE f.ent_id IN (SELECT ent_id FROM srop_mem1 WHERE k1 = ks.k)
) t
GROUP BY k, c1, t1;

SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE srop_off1 AS
SELECT k, c1, t1, count(*) AS cnt, sum(c2) AS sc2, min(c2) AS minc2, max(c2) AS maxc2
FROM (VALUES (1::bigint), (500::bigint)) AS ks(k),
LATERAL (
    SELECT f.c1, f.t1, f.c2
    FROM srop_facts1 f
    WHERE f.ent_id IN (SELECT ent_id FROM srop_mem1 WHERE k1 = ks.k)
) t
GROUP BY k, c1, t1;
RESET sift.enable_agg;
RESET sift.enable_scan;

SELECT count(*) = 0 AS f01_parity_exact FROM (
    (TABLE srop_on1 EXCEPT ALL TABLE srop_off1)
    UNION ALL
    (TABLE srop_off1 EXCEPT ALL TABLE srop_on1)
) d;

-- Case 2: >=25% dirty keys triggers opt-stream rebind on all untouched keys.
CREATE TABLE srop_mem2 (
    ent_id bigint NOT NULL,
    k1 bigint NOT NULL,
    PRIMARY KEY (ent_id, k1)
) WITH (autovacuum_enabled = false);

CREATE TABLE srop_facts2 (
    id bigint PRIMARY KEY,
    ent_id bigint NOT NULL,
    ts date NOT NULL,
    c1 int NOT NULL,
    c2 double precision NOT NULL,
    t1 text NOT NULL,
    t2 text NOT NULL,
    t3 text NOT NULL,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO srop_mem2 SELECT k, k FROM generate_series(1, 500) k;
INSERT INTO srop_facts2
SELECT (k * 100 + m * 10 + r) AS id,
       k AS ent_id,
       date '2025-01-01' + ((m - 1) * 31 + r) AS ts,
       (k + r) % 10 AS c1,
       ((k + r) % 10)::double precision AS c2,
       'a' || ((k + r) % 5) AS t1,
       'b' || ((k + m) % 5) AS t2,
       'c' || ((m + r) % 5) AS t3,
       jsonb_build_object('m', jsonb_build_object(
           'm1', (5 + (r % 5))::numeric,
           'm2', (6 + (m % 4))::numeric
       )) AS doc
FROM generate_series(1, 500) k,
     generate_series(1, 6) m,
     generate_series(1, 3) r;

VACUUM (FREEZE, ANALYZE) srop_facts2, srop_mem2;

CREATE INDEX srop_col2 ON srop_facts2 USING sift_col (id, ent_id, ts, c1, c2, t1, t2, t3, doc)
    WITH (key_order = 'ent_id,ts', preagg = 'off', track_changes = 'ctid', paths = 'doc.m.* float8');
CREATE INDEX srop_scope2 ON srop_facts2 USING sift_scope (ent_id, ts)
    WITH (base = 'srop_col2', pairs = 'srop_mem2(ent_id, k1)',
          dims = 'c1, t1, t2, t3',
          measures = 'c1, c2, doc.m.*: [6.0, 8.0]',
          refresh = 'manual');

-- Batch 1 (24% dirty: seeded opt_writers)
INSERT INTO srop_facts2
SELECT (800000 + k), k, date '2025-07-15', 3, 7.5, 'a1', 'b1', 'c1', '{"m":{"m1":7,"m2":8}}'::jsonb
FROM generate_series(1, 120) k;
SELECT * FROM sift.maintain('srop_col2') \g /dev/null
SELECT * FROM sift.maintain('srop_scope2') \g /dev/null

-- Batch 2 (26% dirty: skips opt_writers_seed and rebinds all 370 untouched keys)
INSERT INTO srop_facts2
SELECT (900000 + k), k, date '2025-07-16', 4, 8.5, 'a2', 'b2', 'c2', '{"m":{"m1":8,"m2":9}}'::jsonb
FROM generate_series(1, 130) k;
SELECT * FROM sift.maintain('srop_col2') \g /dev/null

SELECT sift._test_f2_scope_pack_stats(true) \g /dev/null
SELECT sift._test_f2_scope_packed_read_blocks(true) \g /dev/null
SELECT * FROM sift.maintain('srop_scope2') \g /dev/null

SELECT decompressed_bytes <= 32 * 1024 * 1024 AS f02_decomp_bounded,
       sift._test_f2_scope_packed_read_blocks(false) <= 800 AS f02_packed_reads_bounded
FROM sift._test_f2_scope_pack_stats(false);

SELECT count(*) AS f02_check_problems FROM sift.check('srop_scope2', true);

CREATE TEMP TABLE srop_on2 AS
SELECT k, c1, t1, count(*) AS cnt, sum(c2) AS sc2, min(c2) AS minc2, max(c2) AS maxc2
FROM (VALUES (1::bigint), (250::bigint)) AS ks(k),
LATERAL (
    SELECT f.c1, f.t1, f.c2
    FROM srop_facts2 f
    WHERE f.ent_id IN (SELECT ent_id FROM srop_mem2 WHERE k1 = ks.k)
) t
GROUP BY k, c1, t1;

SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE srop_off2 AS
SELECT k, c1, t1, count(*) AS cnt, sum(c2) AS sc2, min(c2) AS minc2, max(c2) AS maxc2
FROM (VALUES (1::bigint), (250::bigint)) AS ks(k),
LATERAL (
    SELECT f.c1, f.t1, f.c2
    FROM srop_facts2 f
    WHERE f.ent_id IN (SELECT ent_id FROM srop_mem2 WHERE k1 = ks.k)
) t
GROUP BY k, c1, t1;
RESET sift.enable_agg;
RESET sift.enable_scan;

SELECT count(*) = 0 AS f02_parity_exact FROM (
    (TABLE srop_on2 EXCEPT ALL TABLE srop_off2)
    UNION ALL
    (TABLE srop_off2 EXCEPT ALL TABLE srop_on2)
) d;

DROP TABLE srop_on1, srop_off1, srop_on2, srop_off2;
DROP TABLE srop_facts1, srop_mem1, srop_facts2, srop_mem2 CASCADE;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
