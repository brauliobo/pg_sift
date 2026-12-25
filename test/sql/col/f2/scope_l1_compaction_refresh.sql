\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=512';

CREATE SCHEMA scope_l1_compaction_refresh;
SET search_path = scope_l1_compaction_refresh, public;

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

-- Wide scope k1 = 1 owning 500 entities, 32 rows each = 16,000 rows (~32 granules in L2).
INSERT INTO mem1 SELECT e, 1 FROM generate_series(1, 500) e;
INSERT INTO facts
SELECT ((e - 1) * 32 + r) AS id,
	   e AS ent_id,
	   date '2025-01-01' + (r % 28) AS ts,
	   (e + r) % 20 AS d1,
	   (e % 100) + r AS val
FROM generate_series(1, 500) e, generate_series(1, 32) r;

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
$$SELECT count(DISTINCT ent_id), count(*), sum(val) FROM facts
WHERE ent_id IN (SELECT ent_id FROM mem1 WHERE k1 = 1)$$ AS q_dist \gset

SELECT 'baseline',
	pg_temp.derived_same(:'q_dim'),
	pg_temp.derived_same(:'q_month'),
	pg_temp.derived_same(:'q_dist'),
	pg_temp.derived_clean('scope_a');

-- Batch 1: append 1,500 rows into a new L1 part (no retirement).
INSERT INTO facts
SELECT 100000 + i, 1 + (i % 500), date '2025-02-01' + (i % 28), i % 20, 50 + (i % 80)
FROM generate_series(1, 1500) i;
SELECT bool_or(sift._test_f2_slab_flush('col_idx', part_id, key_lo)) AS b1_flushed
FROM sift._test_f2_partitions('col_idx') WHERE has_slab \gset

SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT * FROM sift.maintain('scope_a') \gset
SELECT 'batch1',
	s.full = 0 AS no_full,
	s.parts = 1 AS parts_refresh,
	s.granules * 4 < :full_granules AS delta_only,
	pg_temp.derived_same(:'q_dim') AS dim_ok,
	pg_temp.derived_same(:'q_month') AS month_ok,
	pg_temp.derived_same(:'q_dist') AS dist_ok,
	pg_temp.derived_clean('scope_a') AS clean
FROM sift._test_f2_scope_build_stats(false) s;

-- Batch 2: append 1,500 rows and compact only the two small L1 parts while L2 stays untouched.
INSERT INTO facts
SELECT 200000 + i, 1 + (i % 500), date '2025-03-01' + (i % 28), i % 20, 50 + (i % 80)
FROM generate_series(1, 1500) i;
SELECT bool_or(sift._test_f2_slab_flush('col_idx', part_id, key_lo)) AS b2_flushed
FROM sift._test_f2_partitions('col_idx') WHERE has_slab \gset

WITH l1_gens AS (
	SELECT array_agg(part_gen ORDER BY part_gen) AS ids
	FROM sift._test_f2_parts('col_idx', 1, NULL)
	WHERE nrows <= 2000
)
SELECT 'l1_compacted', array_length(ids, 1) = 2, done
FROM l1_gens, sift._test_f2_compact('col_idx', 1, NULL, l1_gens.ids);

SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT * FROM sift.maintain('scope_a') \gset
SELECT 'batch2',
	s.full = 0 AS no_full,
	s.parts = 1 AS parts_refresh,
	s.granules * 2 < :full_granules AS l2_untouched,
	pg_temp.derived_same(:'q_dim') AS dim_ok,
	pg_temp.derived_same(:'q_month') AS month_ok,
	pg_temp.derived_same(:'q_dist') AS dist_ok,
	pg_temp.derived_clean('scope_a') AS clean
FROM sift._test_f2_scope_build_stats(false) s;

DROP TABLE facts, mem1;
DROP SCHEMA scope_l1_compaction_refresh;
DROP EXTENSION pg_sift_test, pg_sift;
