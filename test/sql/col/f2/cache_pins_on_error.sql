-- What a backend keeps between statements gives way to errors and to its budget, and a worker's step gives way to the work above it:
-- a failed write hands the pages it took to the orphan sweep (sift.check then finds no leak); a failed reload of the plan snapshot leaves nothing in it; the indexes of the manifests by
-- address stay at 64 however many relations a statement reads; the index-only scan nodes that never run leave with their query; a step of the whole relation compacts one partition,
-- and a step at a lower tier yields once a higher one waits; a part pin an error interrupts is given back (sift.test_dsm_fail names the failure each time).
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
\set VERBOSITY terse

-- A slab append that took its pages and failed: the next sift.check sweeps them and finds no leaked block
CREATE TABLE st (id int, v int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO st SELECT i, i FROM generate_series(1, 5000) i;
SELECT sift.maintain('st') IS NOT NULL AS maintained;
SELECT count(*) AS clean FROM sift.check('st', true);
SET sift.test_dsm_fail = 'l0_slab_append';
BEGIN;
DELETE FROM st WHERE id < 4;
INSERT INTO st VALUES (1, 1), (2, 2);
COMMIT;
RESET sift.test_dsm_fail;
SELECT count(*) AS problems FROM sift.check('st', true);
SELECT count(*) AS rows FROM st;

-- A heap-reference append of a sift_col index that took its pages and failed: the same
CREATE TABLE hr (id int, v int) WITH (autovacuum_enabled = false);
CREATE INDEX hr_idx ON hr USING sift_col (id, v);
INSERT INTO hr SELECT i, i FROM generate_series(1, 5000) i;
SELECT sift.maintain('hr_idx') IS NOT NULL AS maintained;
SELECT count(*) AS clean FROM sift.check('hr_idx', true);
SET sift.test_dsm_fail = 'l0_href_append';
BEGIN;
DELETE FROM hr WHERE id < 4;
INSERT INTO hr VALUES (1, 1), (2, 2);
COMMIT;
RESET sift.test_dsm_fail;
SELECT count(*) AS problems FROM sift.check('hr_idx', true);
SELECT count(*) AS rows FROM hr;

-- A flush of a hot directory of a sift_col index that wrote its part and failed to publish it: the same
CREATE TABLE sh (id int, v int) WITH (autovacuum_enabled = false);
CREATE INDEX sh_idx ON sh USING sift_col (id, v);
INSERT INTO sh SELECT i, i FROM generate_series(1, 50) i;
SELECT sift._test_f2_l0_hot_promote('sh_idx', true) AS hot;
INSERT INTO sh VALUES (51, 51);
SELECT part_id AS sh_part FROM sift._test_f2_partitions('sh_idx') \gset
SET sift.test_dsm_fail = 'l0_hot_flush';
SELECT sift._test_f2_slab_flush('sh_idx', :sh_part, NULL);
RESET sift.test_dsm_fail;
SELECT count(*) AS problems FROM sift.check('sh_idx', true);
SELECT count(*) AS rows FROM sh;

-- Reloads of the plan snapshot of 202 partitions that fail while they read: the snapshot is no larger after the next reload than after the last good one
CREATE TABLE pc (v int);
CREATE INDEX pc_idx ON pc USING sift_store_test (v);
SELECT sift._test_f2_init('pc_idx');
SELECT sift._test_f2_add_part('pc_idx', 1, NULL, 100, 0, 1) > 0 AS added;
SELECT sift._test_f2_split('pc_idx', 1, NULL, 1000) > 1 AS split;
SELECT part_id AS tail_id FROM sift._test_f2_partitions('pc_idx') WHERE key_lo = 1000 \gset
SELECT sift._test_f2_split_many('pc_idx', :tail_id, 1000, 200, 1001);
SELECT partitions, parts FROM sift._test_f2_plan_snapshot('pc_idx');
SELECT cache_total AS before_reloads FROM sift._test_col_dict_cache() \gset
SELECT sift._test_f2_add_part('pc_idx', 1, NULL, 10, 300, 7000) > 0 AS added;
SET sift.test_dsm_fail = 'part_list_install';
SELECT parts FROM sift._test_f2_plan_snapshot('pc_idx');
RESET sift.test_dsm_fail;
SELECT sift._test_f2_add_part('pc_idx', 1, NULL, 10, 320, 7100) > 0 AS added;
SET sift.test_dsm_fail = 'part_list_install';
SELECT parts FROM sift._test_f2_plan_snapshot('pc_idx');
RESET sift.test_dsm_fail;
SELECT sift._test_f2_add_part('pc_idx', 1, NULL, 10, 340, 7200) > 0 AS added;
SET sift.test_dsm_fail = 'part_list_install';
SELECT parts FROM sift._test_f2_plan_snapshot('pc_idx');
RESET sift.test_dsm_fail;
SELECT partitions, parts FROM sift._test_f2_plan_snapshot('pc_idx');
SELECT cache_total - :before_reloads < 16384 AS nothing_left_behind FROM sift._test_col_dict_cache();

-- Index fetches from 80 partitions in one statement: the backend keeps the indexes of 64 of them
CREATE TABLE lp (id int, v int) PARTITION BY LIST (id);
DO $$ BEGIN FOR i IN 1..80 LOOP EXECUTE format('CREATE TABLE lp_%s PARTITION OF lp FOR VALUES IN (%s) USING sift_table', i, i); END LOOP; END $$;
INSERT INTO lp SELECT i % 80 + 1, i FROM generate_series(1, 8000) i;
CREATE INDEX lp_v ON lp (v);
VACUUM ANALYZE lp;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET max_parallel_workers_per_gather = 0;
SET sift.enable_agg = off;
SELECT sum(id) FROM lp WHERE v BETWEEN 1 AND 400;
SELECT sift._test_f2_tid_indexes() AS kept;
RESET enable_bitmapscan;
RESET sift.enable_agg;

-- Index-only scans that never run (an InitPlan nobody asks): nothing of them is pending once their statements end
CREATE TABLE io (id int, v int);
CREATE INDEX io_i ON io USING sift_col (id, v);
INSERT INTO io SELECT i, i % 7 FROM generate_series(1, 1000) i;
VACUUM ANALYZE io;
SET sift.enable_agg = off;
CREATE FUNCTION io_plan(q text) RETURNS TABLE ("QUERY PLAN" text) LANGUAGE plpgsql AS $$
BEGIN
	RETURN QUERY EXECUTE 'EXPLAIN (COSTS OFF) ' || q;
END $$;
SELECT regexp_replace("QUERY PLAN", 'InitPlan (expr_)?(\d+)', 'InitPlan \2') AS "QUERY PLAN" FROM io_plan('SELECT CASE WHEN random() < 0 THEN (SELECT id FROM io ORDER BY id LIMIT 1) END');
BEGIN;
SELECT CASE WHEN random() < 0 THEN (SELECT id FROM io ORDER BY id LIMIT 1) END AS never;
SELECT CASE WHEN random() < 0 THEN (SELECT id FROM io ORDER BY id LIMIT 1) END AS never;
SELECT CASE WHEN random() < 0 THEN (SELECT id FROM io ORDER BY id LIMIT 1) END AS never;
SELECT sift._test_col_ioss_pending() AS pending;
COMMIT;
RESET sift.enable_agg;
RESET enable_seqscan;
RESET max_parallel_workers_per_gather;

-- A step of the whole relation (part_id 0) compacts the first partition that needs it and asks for another step for the next one
CREATE TABLE cs (v int);
CREATE INDEX cs_idx ON cs USING sift_store_test (v);
SELECT sift._test_f2_init('cs_idx');
SELECT sift._test_f2_add_part('cs_idx', 1, NULL, 100, 0, 1) > 0 AS added;
SELECT sift._test_f2_split('cs_idx', 1, NULL, 1000) AS hi_id \gset
SELECT count(sift._test_f2_add_part('cs_idx', 1, NULL, 20, 100 + 20 * i, 1000 + 20 * i)) AS low_l0 FROM generate_series(0, 6) i;
SELECT count(sift._test_f2_add_part('cs_idx', :hi_id, 1000, 20, 1000 + 20 * i, 9000 + 20 * i)) AS high_l0 FROM generate_series(0, 6) i;
SELECT sift._test_f2_compact_step('cs_idx', 0, 1) AS step;
SELECT key_lo, nparts FROM sift._test_f2_partitions('cs_idx') ORDER BY key_lo NULLS FIRST;

-- A step of a lower tier (P2) whose partition has two groups yields after the first once a request of a higher tier (P1) found no worker
CREATE TABLE cy (v int);
CREATE INDEX cy_idx ON cy USING sift_store_test (v);
SELECT sift._test_f2_init('cy_idx');
SELECT count(sift._test_f2_add_part('cy_idx', 1, NULL, 50, 50 * i, 1 + 50 * i, 0, 1)) AS l1 FROM generate_series(0, 7) i;
SELECT count(sift._test_f2_add_part('cy_idx', 1, NULL, 20, 1000 + 20 * i, 5000 + 20 * i)) AS l0 FROM generate_series(0, 6) i;
SELECT sift._test_pacer_starve(1, (extract(epoch FROM clock_timestamp() - '2000-01-01 UTC'::timestamptz) * 1e6)::int8);
SELECT sift._test_f2_compact_step('cy_idx', 1, 2) AS step;
SELECT sift._test_pacer_reset();
SELECT level, count(*) FROM sift._test_f2_parts('cy_idx', 1, NULL) GROUP BY level ORDER BY level;

-- A sift.check whose read of the wide values of a part fails: the pin of the part is given back, and a backend that drops all it keeps keeps no more than before
CREATE TABLE tw (id int, p text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO tw SELECT i, repeat(md5(i::text), 4) FROM generate_series(1, 5000) i;
SELECT sift.maintain('tw') IS NOT NULL AS maintained;
SELECT count(*) AS clean FROM sift.check('tw', true);
DISCARD ALL;
SELECT cache_total AS kept_clean FROM sift._test_col_dict_cache() \gset
SET sift.test_dsm_fail = 'wide_extents';
SELECT count(*) FROM sift.check('tw', true);
SELECT count(*) FROM sift.check('tw', true);
RESET sift.test_dsm_fail;
DISCARD ALL;
SELECT cache_total - :kept_clean AS kept_after_errors FROM sift._test_col_dict_cache();

-- P0-01: post-WAL manifest_drop_snap on sift_col (track_changes = 'ctid') CoW col_delta dir keeps committed blocks live
CREATE TABLE cdc (id int PRIMARY KEY, a int, b int, pad text) WITH (autovacuum_enabled = false);
CREATE INDEX cdc_idx ON cdc USING sift_col (id, a, b, pad) WITH (track_changes = 'ctid');
INSERT INTO cdc SELECT i, i, 0, 'r' || i FROM generate_series(1, 500) i;
SELECT sift.maintain('cdc_idx') IS NOT NULL AS cdc_maintained;
UPDATE cdc SET b = 1, pad = repeat(md5(id::text), 20) WHERE id <= 60;
SELECT (SELECT bytes FROM sift.index_size_breakdown('cdc_idx') WHERE category = 'col_delta') > 32768 AS cdc_has_dir_chain;
SET enable_seqscan = off;
SELECT count(*) AS cdc_warm FROM cdc WHERE b >= 0;
RESET enable_seqscan;
BEGIN;
SET LOCAL sift.test_dsm_fail = 'manifest_drop_snap';
UPDATE cdc SET b = 99, pad = repeat(md5((id + 1000)::text), 20) WHERE id BETWEEN 61 AND 120;
COMMIT;
SELECT count(*) = 0 AS cdc_clean_after_dsm_fail FROM sift.check('cdc_idx', true);
UPDATE cdc SET b = 2, pad = repeat(md5((id + 2000)::text), 20) WHERE id BETWEEN 61 AND 120;
SELECT count(*) = 0 AS cdc_clean_after_next_update FROM sift.check('cdc_idx', true);
SET enable_seqscan = off;
SELECT count(*) AS cdc_total,
       count(*) FILTER (WHERE b = 1) AS cdc_b1,
       count(*) FILTER (WHERE b = 2) AS cdc_b2,
       count(*) FILTER (WHERE b = 99) AS cdc_b99
FROM cdc WHERE b >= 0;
RESET enable_seqscan;

-- P0-03: Phase-1 post-WAL manifest_drop_snap in hot-shard L0 flush syncs shm->dir_blk and requeues draining_slab_blk
CREATE TABLE sh_p1 (id int, v int) WITH (autovacuum_enabled = false);
CREATE INDEX sh_p1_idx ON sh_p1 USING sift_col (id, v);
INSERT INTO sh_p1 SELECT i, i FROM generate_series(1, 50) i;
SELECT sift._test_f2_l0_hot_promote('sh_p1_idx', true) AS sh_p1_hot;
INSERT INTO sh_p1 VALUES (51, 51), (52, 52);
SET enable_seqscan = off;
SELECT count(*) AS sh_p1_warm FROM sh_p1 WHERE id > 0;
RESET enable_seqscan;
SELECT part_id AS sh_p1_part FROM sift._test_f2_partitions('sh_p1_idx') \gset
BEGIN;
SET LOCAL sift.test_dsm_fail = 'manifest_drop_snap';
SELECT sift._test_f2_slab_flush('sh_p1_idx', :sh_p1_part, NULL);
COMMIT;
SELECT count(*) = 0 AS sh_p1_clean_after_p1_fail FROM sift.check('sh_p1_idx', true);
SELECT has_slab AS sh_p1_has_slab_after_p1_fail FROM sift._test_f2_partitions('sh_p1_idx');
INSERT INTO sh_p1 VALUES (53, 53);
SELECT sift._test_f2_slab_flush('sh_p1_idx', :sh_p1_part, NULL) IS NOT NULL AS sh_p1_flushed_after;
SELECT has_slab AS sh_p1_has_slab_after_drain FROM sift._test_f2_partitions('sh_p1_idx');
SELECT count(*) = 0 AS sh_p1_clean_after_drain FROM sift.check('sh_p1_idx', true);
SET enable_seqscan = off;
SELECT count(*) AS sh_p1_idx_rows, sum(v) AS sh_p1_idx_sum FROM sh_p1 WHERE id > 0;
RESET enable_seqscan;
SELECT count(*) AS sh_p1_heap_rows, sum(v) AS sh_p1_heap_sum FROM sh_p1;

CREATE TABLE sh_t1 (id int, v int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO sh_t1 SELECT i, i FROM generate_series(1, 50) i;
SELECT sift._test_f2_l0_hot_promote('sh_t1', false) AS sh_t1_hot;
INSERT INTO sh_t1 VALUES (51, 51), (52, 52);
SELECT count(*) AS sh_t1_warm FROM sh_t1;
BEGIN;
SET LOCAL sift.test_dsm_fail = 'manifest_drop_snap';
UPDATE sh_t1 SET v = 510 WHERE id = 51;
COMMIT;
SELECT count(*) = 0 AS sh_t1_clean_after_p1_fail FROM sift.check('sh_t1', true);
SELECT has_slab AS sh_t1_has_slab_after_p1_fail FROM sift._test_f2_partitions('sh_t1');
INSERT INTO sh_t1 VALUES (53, 53);
UPDATE sh_t1 SET v = 510 WHERE id = 51;
SELECT has_slab AS sh_t1_has_slab_after_drain FROM sift._test_f2_partitions('sh_t1');
SELECT count(*) = 0 AS sh_t1_clean_after_drain FROM sift.check('sh_t1', true);
SELECT count(*) AS sh_t1_rows, sum(v) AS sh_t1_sum FROM sh_t1;

DROP TABLE st, hr, sh, pc, lp, io, cs, cy, tw, cdc, sh_p1, sh_t1;
DROP FUNCTION io_plan(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
