-- Strict quantitative CI regression test for P0 scoped F2 bloat & maintenance efficiency:
--   1. Write & WAL amplification across 6 single-partition L0 compactions (no N full-scope rewrites) + incremental chunk_dirty
--   2. Peak, steady-state, and K=8/K=1 bloat ratio + quarantine reuse across K=8 churn cycles
--   3. Pinned-horizon safety (boundary <30% vs >=30% deferring in REPEATABLE READ dblink, then reclaim + shrink)
--   4. Wave L-0: >50% orphan two-sweep recovery
\set ON_ERROR_STOP on
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
CREATE EXTENSION dblink;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE sb_groups (
	entity_id int NOT NULL,
	group_id  int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);

INSERT INTO sb_groups
SELECT e, 1 + ((e - 1) % 30)
FROM generate_series(1, 600) e;

CREATE TABLE sb_facts (
	id         bigint PRIMARY KEY,
	entity_id  int NOT NULL,
	event_date date NOT NULL,
	m1         int NOT NULL,
	m2         float8 NOT NULL,
	pad        text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX sb_facts_idx ON sb_facts USING sift_col (id, entity_id, event_date, m1, m2, pad)
WITH (
	key_order = 'entity_id, event_date',
	scope = 'group_id: entity_id -> sb_groups(entity_id, group_id)',
	track_changes = 'ctid',
	compression = 'none'
);

-- Seed 6,000 rows across 6 partitions (1,000 rows per partition)
SET sift.test_limits = 'f2_granule_rows=64';
SELECT sift._test_f2_split_many('sb_facts_idx', 1, NULL, 5, 100) = 5 AS split_6_parts;

INSERT INTO sb_facts
SELECT i,
       1 + ((i - 1) % 6) * 100 + ((i * 37) % 100),
       DATE '2025-01-01' + ((i % 360) || ' days')::interval,
       (i % 100) + 1,
       ((i % 50) + 1) * 0.5,
       md5(i::text) || md5((i * 3)::text)
FROM generate_series(1, 6000) i;
VACUUM (FREEZE, ANALYZE) sb_groups;
ANALYZE sb_facts;

CREATE FUNCTION pg_temp.sb_flush_slabs() RETURNS void LANGUAGE plpgsql AS $$
DECLARE
	r record;
BEGIN
	FOR r IN SELECT part_id, key_lo FROM sift._test_f2_partitions('sb_facts_idx') WHERE has_slab ORDER BY part_id LOOP
		PERFORM sift._test_f2_slab_flush('sb_facts_idx', r.part_id, r.key_lo);
	END LOOP;
END $$;

SELECT pg_temp.sb_flush_slabs() IS NOT NULL AS init_flush;
SELECT sift._test_f2_scope_refresh('sb_facts_idx') >= 0 AS init_scope;
SELECT sift._test_f2_tail_shrink('sb_facts_idx') IS NOT NULL AS init_shrink;
SELECT (SELECT count(DISTINCT part_id) = 6 FROM sift.parts('sb_facts_idx')) AS six_parts_active;

CREATE FUNCTION pg_temp.sb_agg_ok() RETURNS bool LANGUAGE sql AS $$
	SELECT sift_helpers.agg_check(
		'SELECT g.group_id, count(*) AS n, sum(f.m1) AS s1, sum(f.m2) AS s2 FROM sb_facts f JOIN sb_groups g ON g.entity_id = f.entity_id GROUP BY g.group_id'
	) = 0
$$;

-- ============================================================================
-- 1. Write & WAL amplification across 6 single-partition L0 compactions
-- ============================================================================
CREATE FUNCTION pg_temp.sb_l0_batch(b int) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	INSERT INTO sb_facts
	SELECT 200000 + b * 2000 + i,
	       1 + ((i - 1) % 6) * 100 + (i % 90),
	       DATE '2025-08-01' + ((b * 7 + i) % 30),
	       b * 10,
	       1.5,
	       md5((b * 2000 + i)::text) || md5(((b * 2000 + i) * 3)::text)
	FROM generate_series(1, 360) i;
	PERFORM pg_temp.sb_flush_slabs();
END $$;

SELECT pg_temp.sb_l0_batch(1) IS NOT NULL AS l1;
SELECT pg_temp.sb_l0_batch(2) IS NOT NULL AS l2;
SELECT pg_temp.sb_l0_batch(3) IS NOT NULL AS l3;
SELECT pg_temp.sb_l0_batch(4) IS NOT NULL AS l4;
SELECT pg_temp.sb_l0_batch(5) IS NOT NULL AS l5;
SELECT pg_temp.sb_l0_batch(6) IS NOT NULL AS l6;

SELECT (sift._test_f2_scope_build_stats(true)).last_mode IS NOT NULL AS reset_wal_stats,
       meta_gen AS gen0,
       bytes AS scope_bytes0
FROM sift.scope_stats('sb_facts_idx') \gset
SELECT pg_current_wal_insert_lsn() AS lsn0 \gset

DO $$
DECLARE
	step text;
	steps int := 0;
BEGIN
	FOR j IN 1..20 LOOP
		step := sift._test_f2_compact_step('sb_facts_idx', 0, 1);
		steps := steps + 1;
		EXIT WHEN step = 'done';
	END LOOP;
	IF steps < 6 THEN
		RAISE EXCEPTION 'expected multi-partition compaction steps (>= 6), got %', steps;
	END IF;
END $$;

SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'lsn0')::bigint AS wal_bytes,
       (meta_gen - :gen0) AS scope_gen_delta,
       bytes AS scope_bytes_after
FROM sift.scope_stats('sb_facts_idx') \gset

SELECT ("full" + parts + dirty + combined) AS scope_rewrites
FROM sift._test_f2_scope_build_stats(true) \gset

-- Hard bounds: 6 single-partition L0 compactions must NOT cause 6 scope rewrites (<= 1 rewrite, WAL << 6 * scope_bytes)
SELECT :scope_rewrites <= 1 AS no_per_part_scope_rewrite,
       :scope_gen_delta <= 1 AS bounded_meta_gen_delta,
       :wal_bytes <= greatest(:scope_bytes0 * 3, 1024 * 1024) + 1048576 AS bounded_wal_amp,
       pg_temp.sb_agg_ok() AS parity_after_compact;

-- Verify incremental chunk_dirty works for partial compaction when a named part IS retired
SELECT sift._test_f2_scope_refresh('sb_facts_idx') >= 0 AS sync_scope;
SELECT ("full" = 0) AS incremental_not_full
FROM sift._test_f2_scope_build_stats(true);
SELECT pg_temp.sb_agg_ok() AS parity_after_refresh;

-- ============================================================================
-- 2. Steady-state bloat ratio + Quarantine reuse across K=8 churn cycles
-- ============================================================================
CREATE TABLE sb_metrics (
	k           int PRIMARY KEY,
	rel_bytes   bigint,
	live_bytes  bigint,
	pending_pct numeric
);

CREATE FUNCTION pg_temp.sb_live_bytes() RETURNS bigint LANGUAGE sql AS $$
	SELECT coalesce((SELECT sum(bytes) FROM sift.parts('sb_facts_idx') WHERE kind = 'immutable'), 0)::bigint
	     + coalesce((SELECT sum(bytes) FROM sift.scope_stats('sb_facts_idx')), 0)::bigint
$$;

CREATE FUNCTION pg_temp.sb_cycle(k int) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
	step text;
	rel_sz bigint;
	live_sz bigint;
	sp record;
BEGIN
	DELETE FROM sb_facts WHERE id BETWEEN (k - 1) * 400 + 1 AND k * 400;
	INSERT INTO sb_facts
	SELECT 100000 + k * 1000 + i,
	       1 + ((i - 1) % 6) * 100 + ((i * 29) % 100),
	       DATE '2025-06-01' + (i % 60),
	       (i % 40) + 1,
	       ((i % 20) + 1) * 0.25,
	       md5((k * 1000 + i)::text) || md5(((k * 1000 + i) * 3)::text)
	FROM generate_series(1, 400) i;
	PERFORM pg_temp.sb_flush_slabs();
	FOR j IN 1..20 LOOP
		step := sift._test_f2_compact_step('sb_facts_idx', 0, 1);
		EXIT WHEN step = 'done';
	END LOOP;
	PERFORM sift._test_f2_scope_refresh('sb_facts_idx');
	PERFORM sift._test_f2_tail_relocate('sb_facts_idx');
	PERFORM sift._test_f2_tail_shrink('sb_facts_idx');
	PERFORM sift._test_f2_reclaim('sb_facts_idx');
	rel_sz := pg_relation_size('sb_facts_idx');
	live_sz := pg_temp.sb_live_bytes();
	SELECT * INTO sp FROM sift.space('sb_facts_idx');
	INSERT INTO sb_metrics
	VALUES (k, rel_sz, live_sz,
	        CASE WHEN sp.relation_blocks > 0 THEN sp.pending_blocks::numeric / sp.relation_blocks ELSE 0 END);
END $$;

SELECT pg_temp.sb_cycle(1) IS NOT NULL AS c1;
VACUUM sb_facts;
SELECT pg_temp.sb_cycle(2) IS NOT NULL AS c2;
VACUUM sb_facts;
SELECT pg_temp.sb_cycle(3) IS NOT NULL AS c3;
VACUUM sb_facts;
SELECT pg_temp.sb_cycle(4) IS NOT NULL AS c4;
VACUUM sb_facts;
SELECT pg_temp.sb_cycle(5) IS NOT NULL AS c5;
VACUUM sb_facts;
SELECT pg_temp.sb_cycle(6) IS NOT NULL AS c6;
VACUUM sb_facts;
SELECT pg_temp.sb_cycle(7) IS NOT NULL AS c7;
VACUUM sb_facts;
SELECT pg_temp.sb_cycle(8) IS NOT NULL AS c8;
VACUUM sb_facts;
SELECT txid_current() > 0 AS drained_xid;
SELECT sift._test_f2_reclaim('sb_facts_idx') >= 0 AS drained_after_cycles;

SELECT max(rel_bytes::numeric / greatest(live_bytes, 1)) <= 2.2 AS peak_bloat_bounded,
       (SELECT rel_bytes::numeric / greatest(live_bytes, 1) FROM sb_metrics WHERE k = 8) <= 1.6 AS steady_bloat_bounded,
       ((SELECT rel_bytes::numeric FROM sb_metrics WHERE k = 8) /
        greatest((SELECT rel_bytes::numeric FROM sb_metrics WHERE k = 1), 1)) <= 1.35 AS k8_vs_k1_bounded,
       max(pending_pct) <= 0.25 AS pending_pct_bounded
FROM sb_metrics;

SELECT 'cycles_bloat_and_reuse_ok' AS check1,
       pending_blocks = 0 AS quarantine_drained,
       (SELECT count(*) = 0 FROM sift.check('sb_facts_idx', true)) AS check_clean_1,
       pg_temp.sb_agg_ok() AS parity_1
FROM sift.space('sb_facts_idx');

-- ============================================================================
-- 3. Pinned-horizon safety (REPEATABLE READ snapshot held in dblink session)
-- ============================================================================
SELECT dblink_connect('sb_holder', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('sb_holder', 'BEGIN ISOLATION LEVEL REPEATABLE READ');
SELECT cnt > 0 AS holder_pinned
FROM dblink('sb_holder', 'SELECT count(*) FROM sb_groups') AS t(cnt bigint);

-- Release < 30% blocks to quarantine with safexid held by sb_holder: tier-2 step is NOT deferred
SELECT sift._test_f2_release('sb_facts_idx', (sift._test_f2_alloc('sb_facts_idx', 8)).start, 8, 'now') IS NOT NULL AS pinned_below_limit;
SELECT pending_blocks > 0 AND sift._test_f2_compact_step('sb_facts_idx', 0, 2) <> 'deferred' AS below_limit_not_deferred
FROM sift.space('sb_facts_idx');

-- Release >= 30% (>= 32 blocks) into quarantine while sb_holder pins horizon: backpressure activates and defers tier-2
SELECT (sift._test_f2_alloc('sb_facts_idx', 256)).start AS pin_ext \gset
SELECT sift._test_f2_release('sb_facts_idx', :pin_ext, 256, 'now') IS NOT NULL AS pinned_over_limit;

SELECT pg_relation_size('sb_facts_idx') AS pinned_size0,
       high_water AS pinned_hw0,
       pending_blocks AS pinned_q0
FROM sift.space('sb_facts_idx') \gset
SELECT :pinned_q0 >= 256 AS quarantine_is_pinned;
SELECT sift._test_f2_compact_step('sb_facts_idx', 0, 2) = 'deferred' AS over_limit_tier2_deferred;

CREATE FUNCTION pg_temp.sb_pinned_churn(k int) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	INSERT INTO sb_facts
	SELECT 300000 + k * 500 + i,
	       1 + ((i - 1) % 6) * 100 + ((i * 29) % 100),
	       DATE '2025-10-01' + (i % 30),
	       i % 50,
	       (i % 25) * 0.5,
	       md5((300000 + k * 500 + i)::text)
	FROM generate_series(1, 150) i;
	PERFORM sift.promote('sb_facts_idx');
	PERFORM sift.maintain('sb_facts_idx');
END $$;

SELECT pg_temp.sb_pinned_churn(1) IS NOT NULL AS p1;
SELECT pg_temp.sb_pinned_churn(2) IS NOT NULL AS p2;
SELECT pg_temp.sb_pinned_churn(3) IS NOT NULL AS p3;
SELECT pg_temp.sb_pinned_churn(4) IS NOT NULL AS p4;
SELECT pg_temp.sb_pinned_churn(5) IS NOT NULL AS p5;
SELECT pg_temp.sb_pinned_churn(6) IS NOT NULL AS p6;

SELECT pg_relation_size('sb_facts_idx') <= (:pinned_size0 * 3) / 2 + 524288 AS pinned_growth_bounded,
       pg_temp.sb_agg_ok() AS pinned_read_parity;

-- Release pinned snapshot and verify prompt quarantine reclamation + tail shrink + check clean
SELECT dblink_exec('sb_holder', 'COMMIT');
SELECT dblink_disconnect('sb_holder');
SELECT sift.maintain('sb_facts_idx') IS NOT NULL AS post_release_maint;
VACUUM sb_facts;
SELECT txid_current() > 0 AS post_release_xid;
SELECT sift._test_f2_reclaim('sb_facts_idx') >= 0 AS post_release_drain;
SELECT sift._test_f2_tail_relocate('sb_facts_idx') >= 0 AS post_release_reloc;
SELECT sift._test_f2_tail_shrink('sb_facts_idx') IS NOT NULL AS post_release_shrink;

SELECT pending_blocks = 0 AS post_release_reclaimed,
       high_water <= :pinned_hw0 AS post_release_shrank,
       (SELECT count(*) = 0 FROM sift.check('sb_facts_idx', true)) AS post_release_check_clean,
       pg_temp.sb_agg_ok() AS post_release_parity
FROM sift.space('sb_facts_idx');

-- Verify planner uses Sift Scope Summary with EXPLAIN (COSTS OFF) (never EXPLAIN SIFT)
CREATE FUNCTION pg_temp.sb_uses_summary() RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	r record;
BEGIN
	FOR r IN EXPLAIN (COSTS OFF)
		SELECT count(*), sum(f.m1) FROM sb_facts f JOIN sb_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5
	LOOP
		IF r."QUERY PLAN" LIKE '%Sift Scope Summary%' THEN
			RETURN true;
		END IF;
	END LOOP;
	RETURN false;
END $$;
SET sift.enable_agg = on;
SET enable_seqscan = off;
SELECT pg_temp.sb_uses_summary() AS uses_scope_summary;

RESET enable_seqscan;
RESET sift.enable_agg;
RESET sift.test_limits;

-- ============================================================================
-- 4. >50% orphans a failed writer left: one sweep confirms and frees them, a second finds none
-- ============================================================================
CREATE TABLE sb_tiny (id int, a bigint) WITH (autovacuum_enabled = false);
INSERT INTO sb_tiny SELECT x, x FROM generate_series(1, 500) x;
CREATE INDEX sb_tiny_i ON sb_tiny USING sift_col (id, a);
BEGIN;
SELECT coalesce(sum(nblocks_out), 0) = 32 AS leaked_over_50pct FROM sift._test_f2_alloc_stream('sb_tiny_i', 32);
ROLLBACK;
SELECT sift._test_f2_sweep('sb_tiny_i') >= 32 AS sweep1_recovered_over_50pct;
SELECT sift._test_f2_sweep('sb_tiny_i') = 0 AS sweep2_found_none;
SELECT count(*) = 0 AS tiny_clean_after_sweep2 FROM sift.check('sb_tiny_i', true);

-- >50% unexplained orphans (committed with no failed-writer hint): sweep gives up and check flags them
CREATE TABLE sb_tiny_unexplained (id int, a bigint) WITH (autovacuum_enabled = false);
INSERT INTO sb_tiny_unexplained SELECT x, x FROM generate_series(1, 500) x;
CREATE INDEX sb_tiny_unexplained_i ON sb_tiny_unexplained USING sift_col (id, a);
SELECT coalesce(sum(nblocks_out), 0) = 32 AS leaked_unexplained_over_50pct FROM sift._test_f2_alloc_stream('sb_tiny_unexplained_i', 32);
SELECT sift._test_f2_sweep('sb_tiny_unexplained_i') = 0 AS unexplained_sweep_gave_up;
SELECT count(*) > 0 AS check_flagged_unreferenced FROM sift.check('sb_tiny_unexplained_i', true);
DROP TABLE sb_tiny_unexplained;

-- ============================================================================
-- 5. Scope refresh failure cleanup (no XX002 duplicate release / ErrorContext abort)
-- ============================================================================
INSERT INTO sb_facts
SELECT 400000 + i,
       1 + (i % 600),
       DATE '2025-11-01' + (i % 10),
       (i % 20) + 1,
       1.0,
       md5((400000 + i)::text)
FROM generate_series(1, 100) i;
SELECT pg_temp.sb_flush_slabs() IS NOT NULL AS pre_fail_flush_1;

-- Pre-commit failure (manifest_reserve) inside subxact: no double release, no ErrorContext crash
UPDATE sb_groups SET group_id = 99 WHERE entity_id = 1;
DO $$
BEGIN
	SET LOCAL sift.test_dsm_fail = 'manifest_reserve';
	PERFORM sift._test_f2_scope_refresh('sb_facts_idx', true);
	RAISE EXCEPTION 'expected manifest_reserve error';
EXCEPTION
	WHEN disk_full THEN
		NULL;
END $$;

-- Populate SHM snapshot, insert another batch, then inject post-WAL failure (manifest_drop_snap)
SELECT pg_temp.sb_agg_ok() AS warm_shm_before_post_commit_fail;
INSERT INTO sb_facts
SELECT 401000 + i,
       1 + (i % 600),
       DATE '2025-11-15' + (i % 10),
       (i % 20) + 1,
       1.0,
       md5((401000 + i)::text)
FROM generate_series(1, 100) i;
SELECT pg_temp.sb_flush_slabs() IS NOT NULL AS pre_fail_flush_2;
UPDATE sb_groups SET group_id = 98 WHERE entity_id = 1;

DO $$
BEGIN
	SET LOCAL sift.test_dsm_fail = 'manifest_drop_snap';
	PERFORM sift._test_f2_scope_refresh('sb_facts_idx', true);
	RAISE EXCEPTION 'expected manifest_drop_snap error';
EXCEPTION
	WHEN insufficient_resources THEN
		NULL;
END $$;

SELECT sift._test_f2_scope_refresh('sb_facts_idx') >= 0 AS refresh_ok_after_dsm_fail;
SELECT count(*) = 0 AS clean_after_dsm_fail FROM sift.check('sb_facts_idx', true);
SELECT pg_temp.sb_agg_ok() AS parity_after_dsm_fail;

-- Combined entry_only post-WAL failure (manifest_drop_snap during slab_flush):
-- caller's created partlist pages must NOT be freed to FSM when WAL committed
INSERT INTO sb_facts
SELECT 402000 + i,
       1 + (i % 600),
       DATE '2025-11-20' + (i % 10),
       (i % 20) + 1,
       1.0,
       md5((402000 + i)::text)
FROM generate_series(1, 100) i;
SELECT pg_temp.sb_agg_ok() AS warm_shm_before_combined_fail;

DO $$
DECLARE
	r record;
BEGIN
	SELECT part_id, key_lo INTO r
	FROM sift._test_f2_partitions('sb_facts_idx')
	WHERE has_slab
	ORDER BY part_id
	LIMIT 1;
	IF NOT FOUND THEN
		RAISE EXCEPTION 'expected partition with slab before combined manifest_drop_snap test';
	END IF;
	SET LOCAL sift.test_dsm_fail = 'manifest_drop_snap';
	PERFORM sift._test_f2_slab_flush('sb_facts_idx', r.part_id, r.key_lo);
	RAISE EXCEPTION 'expected manifest_drop_snap error on combined commit';
EXCEPTION
	WHEN insufficient_resources THEN
		NULL;
END $$;

SELECT count(*) = 0 AS clean_after_combined_dsm_fail FROM sift.check('sb_facts_idx', true);
INSERT INTO sb_facts
SELECT 403000 + i,
       1 + (i % 600),
       DATE '2025-11-25' + (i % 10),
       (i % 20) + 1,
       1.0,
       md5((403000 + i)::text)
FROM generate_series(1, 100) i;
SELECT sift.maintain('sb_facts_idx') IS NOT NULL AS maintain_after_combined_dsm_fail;
SELECT count(*) = 0 AS clean_after_combined_maintain FROM sift.check('sb_facts_idx', true);
SELECT pg_temp.sb_agg_ok() AS parity_after_combined_dsm_fail;

DROP TABLE sb_tiny, sb_metrics, sb_facts, sb_groups;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET client_min_messages;
RESET jit;
DROP EXTENSION dblink, pg_sift_helpers, pg_sift_test, pg_sift;
