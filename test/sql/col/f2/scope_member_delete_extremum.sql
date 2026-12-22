\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=512';

CREATE SCHEMA scope_member_delete_extremum;
SET search_path = scope_member_delete_extremum, public;

CREATE TABLE mem1 (
	ent_id bigint NOT NULL,
	k1 bigint NOT NULL,
	PRIMARY KEY (ent_id, k1)
);

CREATE TABLE facts (
	id bigint PRIMARY KEY,
	ent_id bigint NOT NULL,
	ts date NOT NULL,
	d1 int NOT NULL,
	val bigint NOT NULL
);

-- Single-node wide scope (k1 = 1) owning 400 entities, 32 rows each = 12,800 rows (~26 granules <= L1_CAP).
INSERT INTO mem1 SELECT e, 1 FROM generate_series(1, 400) e;
INSERT INTO facts
SELECT ((e - 1) * 32 + r) AS id,
	   e AS ent_id,
	   date '2025-01-01' + (r % 28) AS ts,
	   (e + r) % 20 AS d1,
	   CASE
		   WHEN e = 200 AND r = 1 THEN 999999
		   WHEN e = 201 AND r = 2 THEN -999999
		   ELSE (e % 100) + r
	   END AS val
FROM generate_series(1, 400) e, generate_series(1, 32) r;

VACUUM (FREEZE, ANALYZE) facts, mem1;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, ts, d1, val)
	WITH (key_order = 'ent_id, ts', preagg = 'off', track_changes = 'ctid');

SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
CREATE INDEX scope_a ON facts USING sift_scope (ent_id, ts)
	WITH (base = 'col_idx', pairs = 'mem1(ent_id, k1)', dims = 'd1', measures = 'val', refresh = 'manual');
SELECT granules AS full_granules
FROM sift._test_f2_scope_build_stats(true) \gset

SELECT $$SELECT d1, count(*), sum(val), min(val), max(val) FROM facts
WHERE ent_id IN (SELECT ent_id FROM mem1 WHERE k1 = 1)
GROUP BY d1$$ AS q_dim,
$$SELECT date_trunc('month', ts) AS m, count(*), sum(val), min(val), max(val) FROM facts
WHERE ent_id IN (SELECT ent_id FROM mem1 WHERE k1 = 1)
GROUP BY 1$$ AS q_month,
$$SELECT count(DISTINCT ent_id), count(*), min(val), max(val) FROM facts
WHERE ent_id IN (SELECT ent_id FROM mem1 WHERE k1 = 1)$$ AS q_dist \gset

SELECT 'baseline',
	pg_temp.derived_same(:'q_dim'),
	pg_temp.derived_same(:'q_month'),
	pg_temp.derived_same(:'q_dist'),
	pg_temp.derived_clean('scope_a');

-- Remove 1 non-extremum entity (32 rows) in the same granule neighborhood.
DELETE FROM mem1 WHERE ent_id = 199 AND k1 = 1;
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT * FROM sift.maintain('scope_a') \gset
SELECT 'del_plain',
	s.full = 0 AS no_full,
	s.dirty = 1 AS dirty_refresh,
	s.granules * 4 < :full_granules AS delta_only,
	pg_temp.derived_same(:'q_dim') AS dim_ok,
	pg_temp.derived_same(:'q_month') AS month_ok,
	pg_temp.derived_same(:'q_dist') AS dist_ok,
	pg_temp.derived_clean('scope_a') AS clean
FROM sift._test_f2_scope_build_stats(false) s;

-- Remove 1 entity holding the unique max(val) across scope, dim bucket, month, and day.
DELETE FROM mem1 WHERE ent_id = 200 AND k1 = 1;
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT * FROM sift.maintain('scope_a') \gset
SELECT 'del_max',
	s.full = 0 AS no_full,
	s.dirty = 1 AS dirty_refresh,
	s.granules * 4 < :full_granules AS delta_only,
	pg_temp.derived_same(:'q_dim') AS dim_ok,
	pg_temp.derived_same(:'q_month') AS month_ok,
	pg_temp.derived_same(:'q_dist') AS dist_ok,
	pg_temp.derived_clean('scope_a') AS clean
FROM sift._test_f2_scope_build_stats(false) s;

-- Remove 1 entity holding the unique min(val) across scope, dim bucket, month, and day.
DELETE FROM mem1 WHERE ent_id = 201 AND k1 = 1;
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT * FROM sift.maintain('scope_a') \gset
SELECT 'del_min',
	s.full = 0 AS no_full,
	s.dirty = 1 AS dirty_refresh,
	s.granules * 4 < :full_granules AS delta_only,
	pg_temp.derived_same(:'q_dim') AS dim_ok,
	pg_temp.derived_same(:'q_month') AS month_ok,
	pg_temp.derived_same(:'q_dist') AS dist_ok,
	pg_temp.derived_clean('scope_a') AS clean
FROM sift._test_f2_scope_build_stats(false) s;

DROP TABLE facts, mem1;
DROP SCHEMA scope_member_delete_extremum;
DROP EXTENSION pg_sift_test, pg_sift;
