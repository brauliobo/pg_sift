-- Scope chunk partitioning under heavy key skew, blocked TopK (> 256 keys),
-- L0 slices, large maintenance_work_mem (inline pool & parallel pack caps),
-- and incremental 1-key dirty refresh chunk reuse.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);

-- 300 groups (> 256 -> SIFT_SEC_TOPK_BLOCKS); group 1 owns 80 entities (heavy skew),
-- groups 2..300 own 1 entity each.
INSERT INTO entity_groups
SELECT e, 1 FROM generate_series(1, 80) e
UNION ALL
SELECT 100 + g, g FROM generate_series(2, 300) g;

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	metric int NOT NULL,
	dim_col text NOT NULL,
	excl_col timestamptz
) WITH (autovacuum_enabled = false);

-- Impure granules (interleaved entity_id) + heavy skew toward group 1 (entities 1..80)
INSERT INTO facts
SELECT i,
	CASE WHEN i % 2 = 0 THEN 1 + ((i / 2) % 80)
	     ELSE 102 + ((i / 2) % 299) END,
	timestamptz '2024-01-01' + ((i * 7) % 360) * interval '1 day',
	(i * 13) % 1000,
	'dim_' || (i % 16),
	CASE WHEN i % 25 = 0 THEN timestamptz '2025-01-01' ELSE NULL END
FROM generate_series(1, 30000) i;

VACUUM ANALYZE facts, entity_groups;

CREATE FUNCTION cube_diff(idx regclass) RETURNS bigint LANGUAGE sql AS
$$ SELECT count(*) FROM sift._test_f2_scope_keys(idx, 0) k
	FULL JOIN (
		SELECT g.group_id AS scope_key, count(*) AS rows, ARRAY[sum(f.metric)]::float8[] AS sums
		FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
		WHERE f.excl_col IS NULL
		GROUP BY 1
	) b USING (scope_key)
	WHERE k.rows IS DISTINCT FROM b.rows OR k.sums IS DISTINCT FROM b.sums $$;

-- Build under large maintenance_work_mem to exercise capped inline pool & pack_par window
SET maintenance_work_mem = '1GB';
SET max_parallel_maintenance_workers = 0;
CREATE INDEX facts_skew_idx ON facts USING sift_col (id, entity_id, event_date, metric, dim_col, excl_col)
	WITH (key_order = 'id', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid');

SELECT p.extent_payload_written > 0 AND bool_and(s.scope_bytes >= p.root_payload_written + p.extent_payload_written) AS counts_scope_chunks
FROM sift._test_f2_scope_pack_stats(false) p
CROSS JOIN (VALUES (false), (true)) AS e(exact)
CROSS JOIN LATERAL (SELECT sum(bytes) AS scope_bytes FROM sift.index_size_breakdown('facts_skew_idx', e.exact)
	WHERE category LIKE 'scope\_%') s
GROUP BY p.root_payload_written, p.extent_payload_written \gset
\echo counts_scope_chunks :counts_scope_chunks

SELECT
	(SELECT count(*) FROM sift._test_f2_scope_keys('facts_skew_idx', 0)) = 300 AS all_300_keys,
	cube_diff('facts_skew_idx') AS initial_cube_diff,
	(SELECT count(*) FROM sift.check('facts_skew_idx')) AS initial_problems,
	(SELECT array_length(sift._test_f2_scope_latest('facts_skew_idx', 0, 1, 10), 1) = 10) AS skew_key_latest_ok,
	(SELECT array_length(sift._test_f2_scope_latest('facts_skew_idx', 0, 250, 10), 1) = 10) AS small_key_latest_ok;

-- 1-key dirty refresh on skewed group 1: exact parity + clean chunk reuse
SELECT (sift._test_f2_scope_pack_stats(true)).total_chunks >= 0 AS stats_reset;
INSERT INTO entity_groups VALUES (102, 1);
SELECT sift._test_f2_scope_refresh('facts_skew_idx', true) = 1 AS refreshed_skew_key,
	cube_diff('facts_skew_idx') AS diff_after_skew_refresh,
	(SELECT count(*) FROM sift.check('facts_skew_idx')) AS problems_after_skew_refresh;

SELECT
	p.total_chunks >= 16 AS has_many_chunks,
	p.reused_chunks * 100 / p.total_chunks >= 50 AS skew_refresh_reused_ge_50pct
FROM sift._test_f2_scope_pack_stats(false) p;

-- 1-key dirty refresh on a small group (group 250): exact parity + high chunk reuse
INSERT INTO entity_groups VALUES (103, 250);
SELECT sift._test_f2_scope_refresh('facts_skew_idx', true) = 1 AS refreshed_small_key,
	cube_diff('facts_skew_idx') AS diff_after_small_refresh,
	(SELECT count(*) FROM sift.check('facts_skew_idx')) AS problems_after_small_refresh;

SELECT
	p.reused_chunks * 100 / p.total_chunks >= 85 AS small_refresh_reused_ge_85pct
FROM sift._test_f2_scope_pack_stats(false) p;

DROP INDEX facts_skew_idx;
DROP FUNCTION cube_diff(regclass);
DROP TABLE facts, entity_groups;
DROP EXTENSION pg_sift_test, pg_sift;
