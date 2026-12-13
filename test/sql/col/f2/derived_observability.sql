\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
CREATE SCHEMA derived_obs;
SET search_path = derived_obs, public;

CREATE TABLE groups (tenant_id int, grp int, PRIMARY KEY (tenant_id, grp));
INSERT INTO groups SELECT i % 4, i FROM generate_series(0, 15) i;

CREATE TABLE metrics (id int, grp int, event_date date, val int);
INSERT INTO metrics SELECT i, i % 16, DATE '2025-01-01' + (i % 60), (i % 100) + 1 FROM generate_series(1, 20000) i;
VACUUM (FREEZE, ANALYZE) metrics, groups;

CREATE INDEX metrics_col ON metrics USING sift_col (id, grp, event_date, val)
WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
CREATE INDEX metrics_pa ON metrics USING sift_preagg (grp) INCLUDE (val)
WITH (granularity = 'granule', refresh = 'manual');
CREATE INDEX metrics_proj ON metrics USING sift_proj (grp, id)
WITH (include = 'explicit', refresh = 'manual');
CREATE INDEX metrics_scope ON metrics USING sift_scope (grp, event_date)
WITH (pairs = 'groups(grp, tenant_id) using groups_pkey', measures = 'val', refresh = 'manual');

-- 1. Clean state: non-null space stats and dirty_granules = 0 across all derived AMs
SELECT 'clean status', am,
	free_bytes IS NOT NULL AND free_bytes >= 0 AS has_free,
	reusable_bytes IS NOT NULL AND reusable_bytes >= 0 AS has_reusable,
	meta_bytes IS NOT NULL AND meta_bytes >= 0 AS has_meta,
	slack_bytes IS NOT NULL AND slack_bytes >= 0 AS has_slack,
	dirty_granules = 0 AS clean_granules
FROM sift.status()
WHERE relation IN ('metrics_pa'::regclass, 'metrics_proj'::regclass, 'metrics_scope'::regclass)
ORDER BY am;

SELECT 'clean health', count(*) = 0 AS no_lag
FROM sift.health()
WHERE relation IN ('metrics_pa'::regclass, 'metrics_proj'::regclass, 'metrics_scope'::regclass)
  AND check_name = 'derived_lag';

-- 2. Clean preagg scan: answer parity with stock PG and preagg_scans counter
SET sift.agg_force = on;
CREATE TEMP TABLE expected_clean AS
SELECT grp, sum(val) AS s FROM metrics GROUP BY grp ORDER BY grp;
SET sift.enable_agg = off;
CREATE TEMP TABLE pg_clean AS
SELECT grp, sum(val) AS s FROM metrics GROUP BY grp ORDER BY grp;
SET sift.enable_agg = on;
SELECT 'clean parity', (SELECT count(*) FROM (SELECT * FROM expected_clean EXCEPT SELECT * FROM pg_clean) d) = 0;

SELECT 'preagg clean counters', preagg_scans >= 1 AS has_scans, delta_rows_overlaid = 0 AS zero_overlay, base_fallbacks = 0 AS zero_fallbacks
FROM sift.workers WHERE index = 'metrics_pa'::regclass;

-- 3. Dirty 2 granules on base sift_col and fold into DV via VACUUM
DELETE FROM metrics WHERE id IN (10, 10000);
VACUUM metrics;

SELECT 'dirty preagg status',
	free_bytes IS NOT NULL AND reusable_bytes IS NOT NULL AND meta_bytes IS NOT NULL AND slack_bytes IS NOT NULL AS space_nonnull,
	dirty_granules = 2 AS two_dirty_granules
FROM sift.status('metrics_pa');

SELECT 'dirty other status', am,
	free_bytes IS NOT NULL AND reusable_bytes IS NOT NULL AND meta_bytes IS NOT NULL AND slack_bytes IS NOT NULL AS space_nonnull,
	dirty_granules > 0 AS has_dirty
FROM sift.status()
WHERE relation IN ('metrics_proj'::regclass, 'metrics_scope'::regclass)
ORDER BY am;

SELECT 'dirty health', am,
	EXISTS (
		SELECT 1 FROM sift.health(s.relation) h
		WHERE h.check_name = 'derived_lag'
		  AND h.detail LIKE '%manifest version(s) behind its base (%dirty part(s), %dirty granule(s), ~%bytes to rewrite)'
	) AS rich_lag
FROM sift.status() s
WHERE s.relation IN ('metrics_pa'::regclass, 'metrics_scope'::regclass)
ORDER BY am;

-- 4. Insert L0 rows to trigger delta overlay on preagg scan, verify parity + delta_rows_overlaid > 0
INSERT INTO metrics VALUES (20001, 1, DATE '2025-02-01', 50), (20002, 2, DATE '2025-02-02', 75);
CREATE TEMP TABLE expected_dirty AS
SELECT grp, sum(val) AS s FROM metrics GROUP BY grp ORDER BY grp;
SET sift.enable_agg = off;
CREATE TEMP TABLE pg_dirty AS
SELECT grp, sum(val) AS s FROM metrics GROUP BY grp ORDER BY grp;
SET sift.enable_agg = on;
SELECT 'dirty parity', (SELECT count(*) FROM (SELECT * FROM expected_dirty EXCEPT SELECT * FROM pg_dirty) d) = 0;

SELECT 'preagg overlay counters', preagg_scans >= 2 AS scans_inc, delta_rows_overlaid > 0 AS has_overlay
FROM sift.workers WHERE index = 'metrics_pa'::regclass;

-- Flush new rows into a compressed L1 part so sift_proj also lags and exercises reuse + rebuild
INSERT INTO metrics SELECT i, i % 16, DATE '2025-02-01' + (i % 10), (i % 100) + 1 FROM generate_series(20003, 22000) i;
VACUUM (FREEZE, ANALYZE) metrics;
SELECT 'proj dirty after insert',
	dirty_granules > 0 AS has_dirty,
	EXISTS (
		SELECT 1 FROM sift.health('metrics_proj') h
		WHERE h.check_name = 'derived_lag'
		  AND h.detail LIKE '%manifest version(s) behind its base (%dirty part(s), %dirty granule(s), ~%bytes to rewrite)'
	) AS rich_lag
FROM sift.status('metrics_proj');

-- 5. Maintain derived indexes: dirty_granules returns to 0, lag clears, worker churn populated
SELECT 'maintain', relation::text, NOT busy AS ok
FROM (VALUES ('metrics_pa'::regclass), ('metrics_proj'::regclass), ('metrics_scope'::regclass)) t(relation)
CROSS JOIN LATERAL sift.maintain(t.relation)
ORDER BY 2;

SELECT 'after maintain status', am, dirty_granules = 0 AS clean_granules
FROM sift.status()
WHERE relation IN ('metrics_pa'::regclass, 'metrics_proj'::regclass, 'metrics_scope'::regclass)
ORDER BY am;

SELECT 'after maintain health', count(*) = 0 AS no_lag
FROM sift.health()
WHERE relation IN ('metrics_pa'::regclass, 'metrics_proj'::regclass, 'metrics_scope'::regclass)
  AND check_name = 'derived_lag';

SELECT 'worker churn', kind,
	runs >= 1 AS has_runs,
	total_bytes_written >= 0 AND last_bytes_written >= 0 AND total_ms >= 0 AS has_cost,
	rebuilt_batches >= 1 AS has_rebuilt,
	(kind <> 'sift_proj' OR reused_batches >= 1) AS proj_reused,
	last_trigger = 'manual' AS manual_trigger
FROM sift.workers
WHERE index IN ('metrics_pa'::regclass, 'metrics_proj'::regclass, 'metrics_scope'::regclass)
ORDER BY kind;

-- 6. shrink_detail and maint_queue next_run_at column surface
SELECT 'shrink_detail derived', count(*) = 3 AS all_three_ok
FROM (VALUES ('metrics_pa'::regclass), ('metrics_proj'::regclass), ('metrics_scope'::regclass)) t(rel)
CROSS JOIN LATERAL sift_internal.shrink_detail(t.rel) d
WHERE d.block_cause IS NOT NULL;

SELECT 'maint_queue next_run_at', count(*) >= 0 AS surface_ok
FROM sift_internal.maint_queue()
WHERE next_run_at IS NULL OR next_run_at IS NOT NULL;

DROP TABLE expected_clean, pg_clean, expected_dirty, pg_dirty, metrics, groups;
DROP SCHEMA derived_obs;
DROP EXTENSION pg_sift;
