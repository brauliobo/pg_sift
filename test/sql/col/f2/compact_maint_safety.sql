\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
-- Regression coverage for:
-- 1. Parallel sift.maintain() with a standalone sift_scope dependent (no
--    sift_preagg): pre-computes dependent hints outside maint_par_commit_lock
--    and does not treat parallel workers as external vacuum readers in
--    quarantine_backpressure().
-- 2. sift_scope refresh across deletes + col_delta updates with COW read_page
--    caches (read_page_mask saved/cleared via sift_part_set_read_page).
-- 3. Multi-extent DV tail relocation (copy_dv_page must only patch page 0).
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=32,l0_slab_flush_rows=64';

CREATE SCHEMA compact_maint_safety;
SET search_path = compact_maint_safety, public;

CREATE TABLE groups (
    k1 int NOT NULL,
    g_id int NOT NULL,
    PRIMARY KEY (k1, g_id)
);
INSERT INTO groups SELECT g, g / 16 FROM generate_series(0, 4095) g;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    k1 int NOT NULL,
    dt timestamptz NOT NULL,
    v int NOT NULL
) WITH (autovacuum_enabled = off);

CREATE INDEX col_idx ON facts USING sift_col (k1, dt, v)
    WITH (key_order = 'k1, dt', preagg = 'basic');

SELECT sift._test_f2_split_many('col_idx', 1, NULL, 7, 256) > 0;

-- Wave 1: initial data across 8 partitions
INSERT INTO facts
SELECT p * 100000 + i, p * 256 + (i % 200),
       '2025-01-01 00:00:00+00'::timestamptz + (i || ' minutes')::interval,
       (i % 23) + 1
FROM generate_series(0, 7) p, generate_series(1, 512) i;

SET max_parallel_maintenance_workers = 4;
SET maintenance_work_mem = '16MB';

SELECT NOT busy FROM sift.maintain('col_idx');

CREATE INDEX sc_idx ON facts USING sift_scope (k1, dt)
    WITH (base = 'col_idx', pairs = 'groups(k1, g_id) using groups_pkey', measures = 'v', refresh = 'manual');

-- Wave 2: new L0 parts + deletes + col_delta updates across partitions
INSERT INTO facts
SELECT 1000000 + p * 100000 + i, p * 256 + (i % 200),
       '2025-04-01 00:00:00+00'::timestamptz + (i || ' minutes')::interval,
       (i % 19) + 1
FROM generate_series(0, 7) p, generate_series(1, 256) i;

SELECT count(*) > 0 FROM (
    SELECT sift._test_f2_slab_flush('col_idx', part_id, key_lo)
    FROM sift._test_f2_partitions('col_idx')
) s;

DELETE FROM facts WHERE id < 1000000 AND id % 3 = 0;
UPDATE facts SET v = v + 2 WHERE k1 >= 7 * 256 AND id % 17 = 1;

-- Parallel maintain on base index with standalone scope dependent
SELECT NOT busy FROM sift.maintain('col_idx');
SELECT count(*) = 0 FROM sift.check('col_idx', true);

-- Scope refresh across deletes + col_delta + COW read_page caches
SELECT NOT busy FROM sift.maintain('sc_idx');
SELECT count(*) = 0 FROM sift.check('sc_idx', true);

-- Verify scope summary matches heap exactly
SET sift.agg_force = on;
WITH agg AS (
    SELECT g.g_id, count(*) AS cnt, sum(f.v) AS sv
    FROM facts f JOIN groups g ON g.k1 = f.k1
    GROUP BY g.g_id
), ref AS (
    SELECT g.g_id, count(*) AS cnt, sum(f.v) AS sv
    FROM (SELECT * FROM facts) f JOIN groups g ON g.k1 = f.k1
    GROUP BY g.g_id
)
SELECT count(*) = 0
FROM agg FULL OUTER JOIN ref USING (g_id)
WHERE agg.cnt IS DISTINCT FROM ref.cnt OR agg.sv IS DISTINCT FROM ref.sv;

-- Multi-extent DV tail relocation test on a single-partition index
RESET sift.agg_force;
CREATE TABLE dv_facts (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    v int NOT NULL,
    pad text NOT NULL
) WITH (autovacuum_enabled = off);

CREATE INDEX dv_col_idx ON dv_facts USING sift_col (k1, v, pad)
    WITH (key_order = 'k1', preagg = 'off');

-- Build interior bloat (wave 1) and a tail part with many granules (wave 2)
INSERT INTO dv_facts
SELECT i, i % 1000, i % 50, repeat('a', 120)
FROM generate_series(1, 8000) i;
SELECT NOT busy FROM sift.maintain('dv_col_idx');

INSERT INTO dv_facts
SELECT 100000 + i, 2000 + (i % 5000), i % 50, md5(i::text) || md5((i + 1)::text)
FROM generate_series(1, 16000) i;
SELECT NOT busy FROM sift.maintain('dv_col_idx');

-- Free wave 1 to create reusable interior space below wave 2
DELETE FROM dv_facts WHERE id <= 8000;
SELECT NOT busy FROM sift.maintain('dv_col_idx');

-- Scatter deletes across >400 granules of wave 2 (multi-page DV) while below dead-rewrite threshold
DELETE FROM dv_facts WHERE id > 100000 AND id % 31 = 0;
SELECT NOT busy FROM sift.maintain('dv_col_idx');
SELECT count(*) = 0 FROM sift.check('dv_col_idx', true);
SELECT count(*) = 15484 FROM dv_facts;

DROP SCHEMA compact_maint_safety CASCADE;
DROP EXTENSION pg_sift_test, pg_sift;
