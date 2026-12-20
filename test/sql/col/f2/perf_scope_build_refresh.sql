-- Pillar 3 regression gate: Format 2 scope build (clustered vs unclustered entity homes,
-- pure-granule cube shortcut, L1/L2 eviction & BufFile pool spill, CIC scope_validated)
-- and all 5 incremental refresh modes (overlay_skipped, parts, dirty, combined, full).
\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE dim_a (
	entity_id int NOT NULL,
	grp_id int NOT NULL,
	PRIMARY KEY (entity_id, grp_id)
) WITH (autovacuum_enabled = false);

-- 160 entities clustered into 40 groups (4 entities/group, 100 rows/entity = 400 rows/group -> >3x f2_granule_rows=128)
-- so interior granules hold a single entity (pure = true -> preagg cube shortcut without decoding rows) and entity_id order is clustered.
INSERT INTO dim_a
SELECT e, 1 + (e - 1) / 4 FROM generate_series(1, 160) e;
CREATE INDEX dim_a_journal ON dim_a USING sift_col (entity_id, grp_id) WITH (track_changes = 'ctid');
VACUUM (FREEZE, ANALYZE) dim_a;

CREATE TABLE events (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	m01 int NOT NULL,
	m02 int NOT NULL,
	m03 int NOT NULL,
	m04 float8 NOT NULL,
	m05 float8 NOT NULL,
	m06 float8 NOT NULL,
	label text NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 2);

-- 16000 rows: 100 rows per entity across 36 months and 6 measures (~250 granules at f2_granule_rows=64);
-- scrambled on insert with incompressible label so ranged staging builds >= 4 partitions at mwm=512kB.
INSERT INTO events
SELECT i,
       1 + ((i - 1) * 773) % 160,
       date '2023-01-01' + (((i - 1) % 36) || ' months')::interval + ((i % 25) || ' days')::interval,
       (i % 101) + 1,
       (i % 97) + 2,
       (i % 89) + 3,
       ((i % 71) + 1) * 0.5,
       ((i % 59) + 1) * 0.25,
       ((i % 47) + 1) * 0.125,
       md5(i::text) || md5((i * 7)::text)
FROM generate_series(1, 16000) i;
VACUUM (FREEZE, ANALYZE) events;

CREATE FUNCTION scope_agg_ok() RETURNS bool LANGUAGE sql AS $$
	SELECT sift_helpers.agg_check(
		'SELECT d.grp_id, count(*) AS n, sum(e.m01) AS s1, sum(e.m04) AS s4, sum(e.m06) AS s6 FROM events e JOIN dim_a d ON d.entity_id = e.entity_id GROUP BY d.grp_id'
	) = 0
	AND sift_helpers.agg_check(
		'SELECT count(*) AS n, sum(e.m02) AS s2, sum(e.m05) AS s5 FROM events e JOIN dim_a d ON d.entity_id = e.entity_id WHERE d.grp_id = 12'
	) = 0
$$;

CREATE FUNCTION scope_plan_uses_summary(allow_overlay bool DEFAULT false) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE p text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('enable_seqscan', 'off', true);
	p := sift_helpers.plan_text(
		'SELECT count(*) AS n, sum(e.m01) AS s1, sum(e.m04) AS s4 FROM events e JOIN dim_a d ON d.entity_id = e.entity_id WHERE d.grp_id = 12',
		true
	);
	IF allow_overlay THEN
		RETURN p LIKE '%Scope Source: Stored summary%';
	END IF;
	RETURN p LIKE '%Scope Source: Stored summary%' AND p NOT LIKE '%+ overlay%';
END $$;

SET sift.test_limits = 'f2_granule_rows=64,scope_build_mem_min=65536,scope_pool_inline=2048';
SET maintenance_work_mem = '2MB';

-- 3a. Initial build (clustered entity homes): route emitted, pure-granule cube shortcut active on rebuild, eviction/spill exercised.
CREATE INDEX events_clustered_idx ON events USING sift_col (entity_id, event_date, m01, m02, m03, m04, m05, m06)
	WITH (key_order = 'entity_id, event_date',
	      scope = 'g: entity_id -> dim_a(entity_id, grp_id)',
	      track_changes = 'ctid');

SELECT clustered AS is_clustered, nkeys = 40 AS has_40_keys, dirty_keys = 0 AS clean_3a
FROM sift.scope_stats('events_clustered_idx');
SELECT (sift._test_f2_scope_build_stats(true)).last_mode IS NOT NULL AS reset_3a;
SELECT sift._test_f2_scope_rebuild('events_clustered_idx') = 0 AS rebuilt_3a;
SELECT pure > 0 AS used_pure_cubes,
       row_decodes < granules AS avoided_full_row_decode,
       l1_flushes > 0 AS had_l1_flushes,
       (runs > 0 OR evictions > 0 OR l2_spills > 0) AS exercised_evict_or_spill,
       peak_live <= 2 * 2 * 1024 * 1024 AS bounded_peak_live,
       last_mode = 'build' AS mode_is_build
FROM sift._test_f2_scope_build_stats(true);
SELECT scope_agg_ok() AS parity_3a, scope_plan_uses_summary(false) AS summary_plan_3a;
DROP INDEX events_clustered_idx;

-- 3b. Unclustered entity homes: key_order = 'event_date, entity_id' scatters entities so clustered = false and route:0.
CREATE INDEX events_unclustered_idx ON events USING sift_col (entity_id, event_date, m01, m02, m03, m04, m05, m06)
	WITH (key_order = 'event_date, entity_id',
	      scope = 'g: entity_id -> dim_a(entity_id, grp_id)',
	      track_changes = 'ctid');

SELECT NOT clustered AS is_unclustered, nkeys = 40 AS has_40_keys
FROM sift.scope_stats('events_unclustered_idx');
SELECT (regexp_match(sift._test_f2_scope_info('events_unclustered_idx', 0), 'route:([0-9]+)'))[1]::bigint = 0 AS unclustered_zero_route;
SELECT scope_agg_ok() AS parity_3b;
DROP INDEX events_unclustered_idx;

-- 3c. CIC scope_validated with BufFile pool spill (l0 > 2048 and l1 > 2048) and exact cube parity.
SELECT (sift._test_f2_scope_build_stats(true)).last_mode IS NOT NULL AS reset_3c;
CREATE INDEX CONCURRENTLY events_cic_idx ON events USING sift_col (entity_id, event_date, m01, m02, m03, m04, m05, m06)
	WITH (key_order = 'entity_id, event_date',
	      scope = 'g: entity_id -> dim_a(entity_id, grp_id)',
	      track_changes = 'ctid');

SELECT scope_validated_calls = 1 AS cic_validated_once
FROM sift._test_f2_scope_build_stats(true);
SELECT (regexp_match(sift._test_f2_scope_info('events_cic_idx', 0), 'sections=l0:([0-9]+) l1:([0-9]+)'))[1]::bigint > 2048 AS l0_spilled,
       (regexp_match(sift._test_f2_scope_info('events_cic_idx', 0), 'sections=l0:([0-9]+) l1:([0-9]+)'))[2]::bigint > 2048 AS l1_spilled;
SELECT count(*) = 0 AS cic_cube_parity
FROM sift._test_f2_scope_keys('events_cic_idx', 0, NULL) k
FULL JOIN (
	SELECT d.grp_id AS scope_key, count(*) AS rows, sum(e.m01)::float8 AS s1, sum(e.m06)::float8 AS s6
	FROM events e JOIN dim_a d ON d.entity_id = e.entity_id
	GROUP BY 1
) b USING (scope_key)
WHERE k.rows IS DISTINCT FROM b.rows OR k.sums[1] IS DISTINCT FROM b.s1 OR k.sums[6] IS DISTINCT FROM b.s6;
SELECT count(*) = 0 AS cic_check_clean FROM sift.check('events_cic_idx', true);
DROP INDEX events_cic_idx;

-- 3d. All 5 incremental refresh modes on a multi-partition index (overlay_skipped, parts, dirty, combined, full).
SET max_parallel_maintenance_workers = 2;
SET min_parallel_table_scan_size = 0;
SET maintenance_work_mem = '512kB';
CREATE INDEX events_ref_idx ON events USING sift_col (entity_id, event_date, m01, m02, m03, m04, m05, m06, label)
	WITH (key_order = 'entity_id, event_date',
	      scope = 'g: entity_id -> dim_a(entity_id, grp_id)',
	      track_changes = 'ctid');
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '2MB';
SELECT count(*) >= 4 AS multi_partition_for_refresh FROM sift._test_f2_partitions('events_ref_idx');
SELECT sum(granules) AS total_granules FROM sift.parts('events_ref_idx') \gset

-- 3d-1: Edit 3 pairs in dim_a + refresh -> dirty refresh (not full, bounded granule reads).
SELECT (sift._test_f2_scope_build_stats(true)).last_mode IS NOT NULL AS reset_dirty;
INSERT INTO dim_a VALUES (10, 41), (11, 41), (12, 41);
SELECT sift._test_f2_scope_refresh('events_ref_idx', true) = 1 AS refreshed_dirty;
SELECT dirty = 1 AND "full" = 0 AND last_mode = 'dirty' AND granules < (:total_granules * 25) / 100 AS mode_dirty_incremental
FROM sift._test_f2_scope_build_stats(true);
SELECT scope_agg_ok() AS parity_dirty, scope_plan_uses_summary(false) AS plan_dirty;

-- 3d-2: Deleting 30% of one partition folds deletions during VACUUM, triggering bounded partition-local refresh.
SELECT (sift._test_f2_scope_build_stats(true)).last_mode IS NOT NULL AS reset_parts;
DELETE FROM events WHERE entity_id BETWEEN 1 AND 20 AND id % 3 = 0;
VACUUM events;
SELECT parts = 1 AND "full" = 0 AND last_mode = 'parts'
       AND granules > 0 AND 100 * granules <= 45 * :total_granules
       AND granules < (SELECT sum(granules) FROM sift.parts('events_ref_idx') WHERE level = 2) AS bounded_parts_reread
FROM sift._test_f2_scope_build_stats(true);
SELECT scope_agg_ok() AS parity_parts, scope_plan_uses_summary(false) AS plan_parts;

-- 3d-3: Follow-up forced refresh sees the folded partition already refreshed (no-op).
SELECT (sift._test_f2_scope_build_stats(true)).last_mode IS NOT NULL AS reset_part_refresh;
SELECT sift._test_f2_scope_refresh('events_ref_idx', true) = 0 AS already_refreshed_parts;
SELECT scope_agg_ok() AS parity_refreshed_parts, scope_plan_uses_summary(false) AS plan_refreshed_parts;

-- 3d-4: Replace one L2 part (absorbing a promoted L0 part so lineage handoff cannot skip it) and edit pairs while the rewrite is pending.
INSERT INTO events
SELECT 19900 + g, 1 + (g % 5), date '2025-05-01' + g, 5, 6, 7, 1.5, 2.5, 3.5, md5(g::text)
FROM generate_series(1, 10) g;
SELECT sift.promote('events_ref_idx') >= 0 AS promoted_for_combined;
WITH target AS (
	SELECT p.part_id, p.part_gen, d.key_lo FROM sift.parts('events_ref_idx') p
	JOIN sift._test_f2_partitions('events_ref_idx') d USING (part_id)
	WHERE p.level = 2 ORDER BY p.granules, p.part_gen LIMIT 1
),
l0 AS (
	SELECT array_agg(p.part_gen ORDER BY p.part_gen) AS gens
	FROM sift.parts('events_ref_idx') p, target t
	WHERE p.part_id = t.part_id AND p.level = 0
)
SELECT c.done AS replaced_l2, c.new_gen AS replacement_gen
FROM target t, l0, LATERAL sift._test_f2_compact('events_ref_idx', t.part_id, t.key_lo, ARRAY[t.part_gen] || coalesce(l0.gens, ARRAY[]::bigint[])) c \gset
SELECT :'replaced_l2'::bool AND EXISTS (
	SELECT FROM sift.parts('events_ref_idx') WHERE part_gen = :replacement_gen AND level = 2
) AS replacement_l2;
INSERT INTO dim_a VALUES (22, 43), (23, 43);
SELECT (sift._test_f2_scope_build_stats(true)).last_mode IS NOT NULL AS reset_combined_l2;
SELECT sift._test_f2_scope_refresh('events_ref_idx', true) = 1 AS refreshed_combined;
SELECT combined = 1 AND "full" = 0 AND last_mode = 'combined' AND granules > 0
       AND granules < (SELECT sum(granules) FROM sift.parts('events_ref_idx') WHERE level = 2) AS incremental_combined
FROM sift._test_f2_scope_build_stats(true);
SELECT scope_agg_ok() AS parity_combined_l2, scope_plan_uses_summary(false) AS plan_combined_l2;


-- 3d-5: Promoted rows below the L2 watermark are served by the overlay.
DELETE FROM events WHERE id % 5 IN (2, 3, 4);
VACUUM events;
SELECT (sift._test_f2_scope_build_stats(true)).last_mode IS NOT NULL AS reset_overlay;
INSERT INTO events
SELECT 20000 + g, 1 + (g % 20), date '2025-06-01' + (g % 20), 5, 6, 7, 1.5, 2.5, 3.5, md5(g::text)
FROM generate_series(1, 200) g;
SELECT sift.promote('events_ref_idx') >= 0 AS promoted_small;
SELECT sift._test_f2_scope_refresh('events_ref_idx') = 0 AS refresh_skipped_rewrite;
SELECT parts = 0 AND "full" = 0 AND granules = 0 AS below_watermark
FROM sift._test_f2_scope_build_stats(true);
SELECT scope_agg_ok() AS parity_overlay, scope_plan_uses_summary(true) AS plan_overlay;

-- 3d-6: Pending part below the watermark and a pair edit refresh only the affected keys.
SELECT (sift._test_f2_scope_build_stats(true)).last_mode IS NOT NULL AS reset_combined;
INSERT INTO dim_a VALUES (20, 42), (21, 42);
SELECT sift._test_f2_scope_refresh('events_ref_idx', true) = 1 AS refreshed_pending;
SELECT dirty = 1 AND combined = 0 AND "full" = 0 AND last_mode = 'dirty' AS refreshed_keys_only
FROM sift._test_f2_scope_build_stats(true);
SELECT scope_agg_ok() AS parity_combined, scope_plan_uses_summary(false) AS plan_combined;

-- 3d-7: Reconcile a replaced pair set via checkpoint diff.
SET sift.test_limits = 'f2_granule_rows=64,scope_build_mem_min=65536,scope_pool_inline=2048';
CREATE TEMP TABLE saved_pairs_diff AS TABLE dim_a;
TRUNCATE dim_a;
INSERT INTO dim_a SELECT entity_id, grp_id + 100 FROM saved_pairs_diff;
DROP TABLE saved_pairs_diff;
SELECT sift._test_f2_scope_refresh('events_ref_idx', true) >= 0 AS diff_refreshed;
SELECT scope_agg_ok() AS parity_diff, scope_plan_uses_summary(false) AS plan_diff;
SELECT count(*) = 0 AS diff_check_clean FROM sift.check('events_ref_idx', true);

-- 3d-8: A new journal epoch whose replaced pairs cannot be diffed against the pair checkpoint forces the full build over all eligible parts.
SET sift.test_scope_no_checkpoint_diff = on;
CREATE TEMP TABLE saved_pairs AS TABLE dim_a;
TRUNCATE dim_a;
INSERT INTO dim_a SELECT entity_id, grp_id + 100 FROM saved_pairs;
DROP TABLE saved_pairs;
SELECT (sift._test_f2_scope_build_stats(true)).last_mode IS NOT NULL AS reset_full;
SELECT (regexp_match(sift._test_f2_scope_info('events_ref_idx', 0), 'reread_granules=([0-9]+)'))[1]::bigint AS reread_before \gset
SELECT sift._test_f2_scope_refresh('events_ref_idx', true) = 1 AS rebuilt_full;
SELECT "full" = 1 AND last_mode = 'full' AND parts = 0 AND dirty = 0 AND combined = 0
       AND (regexp_match(sift._test_f2_scope_info('events_ref_idx', 0), 'reread_granules=([0-9]+)'))[1]::bigint - :reread_before
           = (SELECT sum(granules) FROM sift.parts('events_ref_idx') WHERE level = 2) AS full_l2_rebuild
FROM sift._test_f2_scope_build_stats(true);
SELECT scope_agg_ok() AS parity_full, scope_plan_uses_summary(false) AS plan_full;
SELECT count(*) = 0 AS ref_check_clean FROM sift.check('events_ref_idx', true);
RESET sift.test_scope_no_checkpoint_diff;

-- 3e. High-multiplicity pair map (5 groups per entity) + scope_batch_entries limit stays sound on F2.
INSERT INTO dim_a
SELECT e, 1 + ((e + k * 7) % 40)
FROM generate_series(1, 80) e, generate_series(1, 4) k
ON CONFLICT DO NOTHING;
SET sift.test_limits = 'f2_granule_rows=64,scope_build_mem_min=65536,scope_pool_inline=16384,scope_batch_entries=64';
SELECT sift._test_f2_scope_refresh('events_ref_idx') >= 0 AS refreshed_multi;
SELECT scope_agg_ok() AS parity_multi;
SELECT count(*) = 0 AS multi_check_clean FROM sift.check('events_ref_idx', true);

RESET sift.test_limits;
RESET maintenance_work_mem;
DROP FUNCTION scope_plan_uses_summary(bool), scope_agg_ok();
DROP TABLE events, dim_a;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET client_min_messages;
RESET jit;
DROP EXTENSION pg_sift_helpers, pg_sift_test, pg_sift;
