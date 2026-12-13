-- Fast end-to-end smoke check:
-- 1. Concurrent build and REINDEX of a scoped index under temp_file_limit = 0 and maintenance_work_mem = 8MB
--    complete without spilling ScopeObjectOutput or entries_pool, matching heap SeqScan parity.
-- 2. Skewed multi-ring build stays within scope_build budget + 4 MB slack while matching heap SeqScan parity.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET TimeZone = 'UTC';
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE m (k int NOT NULL, s int NOT NULL, PRIMARY KEY (k, s)) WITH (autovacuum_enabled = false);
INSERT INTO m SELECT i, i % 64 FROM generate_series(0, 1023) i;

CREATE TABLE t (id int, k int, d date, j jsonb) WITH (autovacuum_enabled = false);
INSERT INTO t
SELECT i,
       (hashint8(i)::bigint & 2147483647) % 1024,
       date '2025-01-01' + i % 731,
       jsonb_build_object('x', i % 37)
FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) m, t;

SET sift.test_limits = 'f2_granule_rows=4096';
SET work_mem = '64kB';
SET maintenance_work_mem = '8MB';
SET max_parallel_maintenance_workers = 0;
SET temp_file_limit = 0;

SELECT temp_bytes AS tb0 FROM pg_stat_database WHERE datname = current_database() \gset
SELECT count(*) >= 0 AS reset_cic_hw FROM sift._test_mem_highwater(true);
CREATE INDEX CONCURRENTLY t_idx ON t USING sift_col (id, k, d, j)
	WITH (key_order = 'k, d', paths = 'j.x int', scope = 's: k -> m(k, s)');
REINDEX INDEX CONCURRENTLY t_idx;
SELECT temp_bytes = :tb0 AS no_temp_bytes FROM pg_stat_database WHERE datname = current_database();
SELECT bool_and(peak <= budget) AS cic_within_budget
FROM sift._test_mem_highwater() WHERE scope IN ('scope_build', 'scope_serial_scan');

-- An insufficient maintenance_work_mem with temp_file_limit = 0 must refuse past the build budget instead of growing unboundedly.
SET maintenance_work_mem = '2MB';
SET sift.test_limits = 'scope_build_mem_min=524288,f2_granule_rows=4096';
DO $$
BEGIN
	BEGIN
		PERFORM sift._test_f2_scope_rebuild('t_idx');
		RAISE EXCEPTION 'expected budget refusal under 2MB maintenance_work_mem and temp_file_limit = 0';
	EXCEPTION WHEN program_limit_exceeded OR configuration_limit_exceeded THEN
		NULL;
	END;
END $$;

RESET temp_file_limit;
RESET work_mem;
RESET maintenance_work_mem;
RESET sift.test_limits;

SELECT count(*) = 0 AS cic_clean FROM sift.check('t_idx', true);
CREATE TEMP VIEW q_cic AS
SELECT count(*), sum(e.id) AS sum_id, sum(e.k) AS sum_k, min(e.d) AS min_d, max(e.d) AS max_d
FROM t e JOIN m g USING (k) WHERE g.s = 3;
SET sift.enable_agg = on;
SET sift.agg_force = on;
CREATE TEMP TABLE a_cic AS TABLE q_cic;
RESET sift.agg_force;
SET sift.enable_agg = off;
SET sift.enable_col_scan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
CREATE TEMP TABLE b_cic AS TABLE q_cic;
RESET sift.enable_agg;
RESET sift.enable_col_scan;
RESET enable_indexscan;
RESET enable_bitmapscan;
SELECT NOT EXISTS (TABLE a_cic EXCEPT ALL TABLE b_cic)
   AND NOT EXISTS (TABLE b_cic EXCEPT ALL TABLE a_cic) AS cic_parity;
DROP TABLE a_cic, b_cic;
DROP VIEW q_cic;

CREATE TABLE skew_g (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO skew_g
SELECT e, 1 FROM generate_series(1, 50) e
UNION
SELECT 51 + (e - 51), 2 + (e % 31) FROM generate_series(51, 200) e;

CREATE TABLE skew_f (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	excl_col timestamptz,
	dim_a int2 NOT NULL,
	metric_1 float8 NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO skew_f
SELECT 1 + ((i - 1) * 7919) % 16384,
       CASE WHEN i % 10 < 4 THEN 1 + (i % 50) ELSE 51 + (i % 150) END,
       timestamptz '2023-01-01 00:00:00+00' + ((i % 730) * interval '1 day'),
       CASE WHEN i % 29 = 0 THEN timestamptz '2025-12-31 00:00:00+00' ELSE NULL END,
       (i % 4)::int2,
       ((i % 20) + 1) * 0.5,
       jsonb_build_object('m00', ((i % 16) + 1) * 0.5, 'm01', ((i % 12) + 1) * 0.25)
FROM generate_series(1, 16384) i;
VACUUM (FREEZE, ANALYZE) skew_g, skew_f;

SET sift.test_limits = 'scope_build_mem_min=524288,f2_granule_rows=512';
SET maintenance_work_mem = '2MB';
SELECT count(*) >= 0 AS reset_hw FROM sift._test_mem_highwater(true);
CREATE INDEX skew_idx ON skew_f USING sift_col (
	id, entity_id, event_date, excl_col, dim_a, metric_1, metrics
) WITH (
	key_order = 'id',
	paths = 'metrics.* float8',
	buckets = 'metrics.*: [3.0, 6.0]',
	scope = 'group_id: entity_id -> skew_g(entity_id, group_id)',
	track_changes = 'ctid'
);
SELECT bool_and(peak <= budget + 4 * 1024 * 1024) AS scope_mem_within_slack
FROM sift._test_mem_highwater() WHERE scope = 'scope_build';
RESET maintenance_work_mem;
RESET sift.test_limits;

SELECT count(*) = 0 AS skew_clean FROM sift.check('skew_idx', true);
CREATE TEMP VIEW q_skew AS
SELECT f.dim_a, count(*), sum(f.metric_1) AS sum_m1, sum((f.metrics->>'m00')::float8) AS sum_m00
FROM skew_f f JOIN skew_g g ON g.entity_id = f.entity_id
WHERE g.group_id = 1 AND f.excl_col IS NULL
GROUP BY 1 ORDER BY 1;
SET sift.enable_agg = on;
SET sift.agg_force = on;
CREATE TEMP TABLE a_skew AS TABLE q_skew;
RESET sift.agg_force;
SET sift.enable_agg = off;
SET sift.enable_col_scan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
CREATE TEMP TABLE b_skew AS TABLE q_skew;
RESET sift.enable_agg;
RESET sift.enable_col_scan;
RESET enable_indexscan;
RESET enable_bitmapscan;
SELECT NOT EXISTS (TABLE a_skew EXCEPT ALL TABLE b_skew)
   AND NOT EXISTS (TABLE b_skew EXCEPT ALL TABLE a_skew) AS skew_parity;
DROP TABLE a_skew, b_skew;
DROP VIEW q_skew;

DROP TABLE t, m, skew_f, skew_g;
DROP EXTENSION pg_sift_test, pg_sift;
