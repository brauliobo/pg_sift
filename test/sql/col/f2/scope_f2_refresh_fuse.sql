-- Track F2 end-to-end coverage: multi-part range fused builds, CIC prebuildable
-- gating, SEC_SCOPE_MEMBER_KEYS on btree-backed pair maps, 1-key refresh with
-- chunk reuse, and repeated delete/compaction rounds preserving entity-month cubes.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;
-- small tables that still split into several key ranges in a parallel build
SET sift.test_limits = 'par_range_granules=1';
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';
SET min_parallel_table_scan_size = 0;

CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups
SELECT e, 1 + ((e - 1 + j * 80) % 240)
FROM generate_series(1, 160) e, generate_series(0, 2) j
ON CONFLICT DO NOTHING;

-- Multiset pairs table (non-unique btree index): not prebuildable for CIC
CREATE TABLE entity_groups_multi (
	entity_id int NOT NULL,
	group_id int NOT NULL
) WITH (autovacuum_enabled = false);
CREATE INDEX entity_groups_multi_idx ON entity_groups_multi (entity_id, group_id);
INSERT INTO entity_groups_multi SELECT entity_id, group_id FROM entity_groups;

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	metric int NOT NULL,
	excl_col bool NOT NULL DEFAULT false
) WITH (autovacuum_enabled = false, parallel_workers = 2);

-- 80000 rows under 2 MB maintenance_work_mem writes multiple parts per range
INSERT INTO facts
SELECT i,
	1 + ((i::int8 * 7919) % 160)::int,
	timestamptz '2025-01-01' + (i % 12960) * interval '10 minutes',
	i % 500,
	(i % 7 = 0)
FROM generate_series(1, 80000) i; -- 80k rows under 2MB maintenance_work_mem forces multi-part staged fused builds (nparts >= 2 per range)
VACUUM ANALYZE facts, entity_groups, entity_groups_multi;

CREATE FUNCTION cube_diff(idx regclass, max_id int DEFAULT 2147483647) RETURNS bigint LANGUAGE sql AS
$$ SELECT count(*) FROM sift._test_f2_scope_keys(idx, 0) k
	FULL JOIN (
		SELECT g.group_id AS scope_key, count(*) AS rows, ARRAY[sum(f.metric)]::float8[] AS sums
		FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
		WHERE f.id <= max_id
		GROUP BY 1
	) b USING (scope_key)
	WHERE k.rows IS DISTINCT FROM b.rows OR k.sums IS DISTINCT FROM b.sums $$;

CREATE FUNCTION info(idx regclass, what text) RETURNS bigint LANGUAGE sql AS
$$ SELECT (regexp_match(sift._test_f2_scope_info(idx, 0), what || '=([0-9]+)'))[1]::bigint $$;

-- 1. Staged multi-part fused build (serial + parallel): nparts > 1 fuses cleanly with 0 reread
SET maintenance_work_mem = '2MB';
SET max_parallel_maintenance_workers = 0;
CREATE INDEX facts_s ON facts USING sift_col (id, entity_id, event_date, metric)
	WITH (key_order = 'entity_id, id', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid');
SELECT info('facts_s', 'parts') >= 2 AS multi_part,
	info('facts_s', 'fused') >= 1 AS fused_ok,
	info('facts_s', 'declined') = 0 AS no_decline,
	info('facts_s', 'reread_granules') = 0 AS zero_reread,
	cube_diff('facts_s') AS cube_differences,
	(SELECT count(*) FROM sift.check('facts_s')) AS problems;
SELECT info('facts_s', 'fused') AS fused_after_s, info('facts_s', 'reread_granules') AS reread_after_s \gset

SET max_parallel_maintenance_workers = 2;
CREATE INDEX facts_p ON facts USING sift_col (id, entity_id, event_date, metric)
	WITH (key_order = 'entity_id, id', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid');
SELECT info('facts_p', 'parts') >= 2 AS par_multi_part,
	info('facts_p', 'fused') > :fused_after_s AS par_fused_ok,
	info('facts_p', 'reread_granules') = :reread_after_s AS par_zero_reread,
	cube_diff('facts_p') AS par_cube_differences,
	(SELECT count(*) FROM sift.check('facts_p')) AS par_problems;
SELECT info('facts_p', 'fused') AS fused_after_p, info('facts_p', 'reread_granules') AS reread_after_p \gset
DROP INDEX facts_p;

-- 2. CIC on prebuildable scope (from_btree = true): emits SEC_SCOPE_MEMBER_KEYS & fast-flips
SET max_parallel_maintenance_workers = 0;
CREATE INDEX CONCURRENTLY facts_cic ON facts USING sift_col (id, entity_id, event_date, metric)
	WITH (key_order = 'entity_id, id', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid');
SELECT info('facts_cic', 'fused') > :fused_after_p AS cic_fused_ok,
	info('facts_cic', 'reread_granules') = :reread_after_p AS cic_zero_reread,
	substring(sift._test_f2_scope_info('facts_cic', 0) from 'prebuilt=[0-9/]+') AS cic_prebuilt,
	sift._test_f2_scope_current('facts_cic', 0) AS cic_current,
	cube_diff('facts_cic') AS cic_cube_differences,
	(SELECT count(*) FROM sift.check('facts_cic')) AS cic_problems;
SELECT info('facts_cic', 'fused') AS fused_after_cic \gset
DROP INDEX facts_cic;

-- 3. CIC on non-prebuildable scope (multiset pairs): skips bs->fuse in Pass 1
CREATE INDEX CONCURRENTLY facts_cic_np ON facts USING sift_col (id, entity_id, event_date, metric)
	WITH (key_order = 'entity_id, id', scope = 'group_id: entity_id -> entity_groups_multi(entity_id, group_id)', track_changes = 'ctid');
SELECT info('facts_cic_np', 'fused') = :fused_after_cic AS cic_np_skipped_fuse,
	(SELECT count(*) FROM sift.check('facts_cic_np')) AS cic_np_problems;
DROP INDEX facts_cic_np;

-- 4. 1-key dirty refresh (chunk reuse), 650-row bulk journal spill refresh, single-key decode budget,
--    and repeated delete/insert compaction rounds preserving SIFT_SMETA_ENTITY_MONTH.
SET maintenance_work_mem = '64MB';
-- (a) 1-key edit on an existing group across >= 16 chunks: reuses >= 85% unchanged chunks, increments dirty (not full)
SELECT (sift._test_f2_scope_build_stats(true)).full >= 0 AS stats_reset_1key;
INSERT INTO entity_groups VALUES (1, 120);
SELECT sift._test_f2_scope_refresh('facts_s', true) = 1 AS refreshed_1key,
	cube_diff('facts_s') AS diff_after_1key,
	(SELECT count(*) FROM sift.check('facts_s')) AS problems_after_1key;
SELECT
	b.dirty = 1 AS dirty_inc_1key,
	b.full = 0 AS full_unchanged_1key,
	p.total_chunks >= 16 AS has_many_chunks,
	p.reused_chunks * 100 / p.total_chunks >= 85 AS chunk_reuse_ge_85pct
FROM sift._test_f2_scope_build_stats(false) b,
	sift._test_f2_scope_pack_stats(false) p;

-- (c) Single-key Sift Scope Summary query on a new summary with nothing pending reads no cold stream: no read mask is built for it
SELECT (sift._test_f2_scope_pack_stats(true)).decompressed_bytes >= 0 AS pack_stats_reset;
SET sift.agg_force = on;
DO $$
DECLARE j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' ||
		'SELECT count(*), sum(f.metric) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1'
		INTO j;
	IF NOT (jsonb_path_exists(j, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")')
		AND NOT jsonb_path_exists(j, '$.**."Scope Fallback"')) THEN
		RAISE EXCEPTION 'expected Sift Scope Summary without fallback, got: %', j;
	END IF;
END $$;
RESET sift.agg_force;
SELECT
	info('facts_s', 'bytes') > 524288 AS object_gt_512k,
	p.decompressed_bytes = 0 AS single_key_no_cold_read,
	p.decompressed_bytes <= 524288 AS single_key_le_512k
FROM sift._test_f2_scope_pack_stats(false) p;

-- (b) Single-transaction 650-row entity_groups edit (> SIFT_KJ_CAP = 506) stays incremental (dirty incremented, full unchanged)
SELECT (sift._test_f2_scope_build_stats(true)).full >= 0 AS stats_reset_bulk;
WITH ins AS (
	INSERT INTO entity_groups
	SELECT e, 1 + ((e - 1 + k) % 240)
	FROM generate_series(1, 130) e, generate_series(10, 14) k
	RETURNING 1
)
SELECT count(*) = 650 AS edited_650_rows FROM ins;
SELECT sift._test_f2_scope_refresh('facts_s', true) = 1 AS refreshed_650,
	cube_diff('facts_s') AS diff_after_650,
	(SELECT count(*) FROM sift.check('facts_s')) AS problems_after_650;
SELECT
	b.dirty = 1 AS dirty_inc_650,
	b.full = 0 AS full_unchanged_650
FROM sift._test_f2_scope_build_stats(false) b;

-- Multiple delete + insert + promote + merge + refresh compaction rounds
DELETE FROM facts WHERE id % 5 = 1 AND id <= 40000;
INSERT INTO facts
SELECT 90000 + i, 1 + (i % 160), timestamptz '2025-06-01' + (i % 2500) * interval '10 minutes', i % 200, (i % 4 = 0)
FROM generate_series(1, 8000) i;
VACUUM facts;
SELECT sift.promote('facts_s') >= 0 AS promoted_1;
SELECT sift.merge('facts_s', force => true) >= 0 AS merged_1;

DELETE FROM facts WHERE id % 5 = 2 AND id <= 60000;
INSERT INTO facts
SELECT 100000 + i, 1 + (i % 160), timestamptz '2025-07-01' + (i % 2500) * interval '10 minutes', i % 300, (i % 3 = 0)
FROM generate_series(1, 8000) i;
VACUUM facts;
SELECT sift.promote('facts_s') >= 0 AS promoted_2;
SELECT sift.merge('facts_s', force => true) >= 0 AS merged_2;

-- The last batch is still below the L2 watermark and belongs to the live overlay.
SELECT sum(rows) FILTER (WHERE level < 2) = 8000 AS last_batch_pending FROM sift.parts('facts_s');
SELECT sift._test_f2_scope_current('facts_s', 0) AS current_at_watermark,
	((('x' || lpad((regexp_match(sift._test_f2_scope_info('facts_s', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int) & 32768) <> 0 AS has_entity_month_after_compact,
	cube_diff('facts_s', 100000) AS diff_after_compact,
	(SELECT count(*) FROM sift.check('facts_s')) AS problems_after_compact;

-- Verify forced scope query matches exact heap SQL GROUP BY
SET sift.agg_force = on;
SELECT g.group_id, count(*), sum(f.metric)
FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
WHERE g.group_id IN (1, 120, 240)
GROUP BY 1 ORDER BY 1;
RESET sift.agg_force;
SELECT g.group_id, count(*), sum(f.metric)
FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
WHERE g.group_id IN (1, 120, 240)
GROUP BY 1 ORDER BY 1;

-- Verify backend scope summary test harness passes (merge, refresh)
SELECT sift._test_scope_summary('merge', 17) LIKE '%failures=0' AS merge_harness_ok,
	sift._test_scope_summary('refresh', 17) LIKE '%failures=0' AS refresh_harness_ok;

DROP TABLE facts, entity_groups, entity_groups_multi;
DROP FUNCTION cube_diff(regclass, int), info(regclass, text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
