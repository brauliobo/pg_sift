\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
CREATE SCHEMA f23_scope_dset_lazy;
SET search_path = f23_scope_dset_lazy, public;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=128';

-- Signed 64-bit entity IDs spanning negative, zero, 32-bit, and > UINT32_MAX values
CREATE TABLE dim_pairs (
	entity_id bigint NOT NULL,
	group_id bigint NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);

INSERT INTO dim_pairs (entity_id, group_id)
SELECT
	CASE (i % 6)
		WHEN 0 THEN -5000000000::bigint - i
		WHEN 1 THEN -42::bigint - i
		WHEN 2 THEN 0::bigint
		WHEN 3 THEN i::bigint
		WHEN 4 THEN 5000000000::bigint + i
		ELSE 9000000000000::bigint + i
	END,
	1 + (i % 4)
FROM generate_series(1, 48) i
ON CONFLICT DO NOTHING;

CREATE TABLE facts (
	id bigint PRIMARY KEY,
	entity_id bigint NOT NULL,
	event_day date NOT NULL,
	dim_a int NOT NULL,
	dim_b int NOT NULL,
	dense_f float8,
	sparse_f float8,
	all_null_f float8,
	deleted_at timestamp
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
	g,
	e.entity_id,
	DATE '2025-01-01' + ((g * 3) % 400),
	(g % 5),
	(g % 7),
	CASE
		WHEN g % 53 = 0 THEN NULL
		WHEN g % 17 = 0 THEN -0.0::float8
		WHEN g % 19 = 0 THEN -1.25e12::float8 - g
		WHEN g % 23 = 0 THEN 1.0e-310::float8
		WHEN g % 29 = 0 THEN 9.75e100::float8
		ELSE ((g % 101) - 50)::float8 * 0.375
	END,
	CASE
		WHEN g % 11 = 0 THEN ((g % 31) - 15)::float8 * 1.125
		ELSE NULL
	END,
	NULL::float8,
	CASE WHEN g % 37 = 0 THEN TIMESTAMP '2025-06-01 00:00:00' ELSE NULL END
FROM generate_series(1, 2400) g
JOIN LATERAL (
	SELECT entity_id FROM dim_pairs ORDER BY entity_id OFFSET ((g - 1) % (SELECT count(*) FROM dim_pairs)) LIMIT 1
) e ON true;

VACUUM (FREEZE, ANALYZE) dim_pairs, facts;

SELECT * FROM sift._test_f2_scope_stream_stats(true) \g /dev/null

CREATE INDEX facts_col ON facts USING sift_col
	(entity_id, event_day, dim_a, dim_b, dense_f, sparse_f, all_null_f, deleted_at)
WITH (key_order = 'entity_id, event_day', preagg = 'off', track_changes = 'ctid');

CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, event_day)
WITH (base = 'facts_col', pairs = 'dim_pairs(entity_id, group_id) using dim_pairs_pkey',
	dims = 'dim_a, dim_b', measures = 'dense_f, sparse_f, all_null_f')
WHERE deleted_at IS NULL;

-- 1. Both Format 2.3 optional streams (0x041E and 0x0421) are physically packed
SELECT 'packed_streams',
	dset_packed_bytes > 0 AS has_dset_stream,
	lazy_group_packed_bytes > 0 AS has_lazy_groups
FROM sift._test_f2_scope_stream_stats(true);

-- 2. Scalar-only queries (all-time, month, year, day-range, unfiltered excl) perform ZERO DISTINCT & ZERO lazy-group reads
SELECT $$SELECT count(*), sum(dense_f), min(dense_f), max(dense_f),
		count(sparse_f), min(sparse_f), max(sparse_f), count(all_null_f), min(all_null_f)
	FROM facts f JOIN dim_pairs p USING (entity_id)
	WHERE p.group_id = 1 AND f.deleted_at IS NULL$$ AS q_scalar \gset

SELECT $$SELECT date_trunc('month', event_day), count(*), min(dense_f), max(dense_f)
	FROM facts f JOIN dim_pairs p USING (entity_id)
	WHERE p.group_id = 1 AND f.deleted_at IS NULL GROUP BY 1 ORDER BY 1$$ AS q_month \gset

SELECT $$SELECT date_trunc('year', event_day), count(*), min(dense_f), max(dense_f)
	FROM facts f JOIN dim_pairs p USING (entity_id)
	WHERE p.group_id = 1 AND f.deleted_at IS NULL GROUP BY 1 ORDER BY 1$$ AS q_year \gset

SELECT $$SELECT count(*), sum(dense_f), min(dense_f), max(dense_f)
	FROM facts f JOIN dim_pairs p USING (entity_id)
	WHERE p.group_id = 1 AND f.deleted_at IS NULL
	  AND f.event_day >= DATE '2025-02-05' AND f.event_day <= DATE '2025-03-19'$$ AS q_days \gset

SELECT $$SELECT count(*), min(dense_f), max(dense_f)
	FROM facts f JOIN dim_pairs p USING (entity_id)
	WHERE p.group_id = 1$$ AS q_unfiltered \gset

SELECT * FROM sift._test_f2_scope_stream_stats(true) \g /dev/null
SELECT 'scalar_parity',
	pg_temp.derived_uses(pg_temp.derived_plan(:'q_scalar'), 'facts_scope') AS uses_scope,
	pg_temp.derived_same(:'q_scalar') AS all_ok,
	pg_temp.derived_same(:'q_month') AS month_ok,
	pg_temp.derived_same(:'q_year') AS year_ok,
	pg_temp.derived_same(:'q_days') AS days_ok,
	pg_temp.derived_same(:'q_unfiltered') AS excl_ok;
SELECT 'scalar_zero_dset_reads',
	dset_stream_reads = 0 AS zero_dset_reads,
	dset_stream_bytes = 0 AS zero_dset_bytes,
	lazy_group_reads = 0 AS zero_lazy_reads
FROM sift._test_f2_scope_stream_stats(true);

-- 3. Signed 64-bit negative and > UINT32_MAX COUNT(DISTINCT entity_id) parity
SELECT $$SELECT p.group_id, count(DISTINCT f.entity_id), count(*), min(dense_f), max(dense_f)
	FROM facts f JOIN dim_pairs p USING (entity_id)
	WHERE p.group_id IN (1, 2, 3, 4) AND f.deleted_at IS NULL
	GROUP BY p.group_id ORDER BY p.group_id$$ AS q_dset \gset

SELECT * FROM sift._test_f2_scope_stream_stats(true) \g /dev/null
SELECT 'dset_i64_parity',
	pg_temp.derived_uses(pg_temp.derived_plan(:'q_dset'), 'facts_scope') AS uses_scope,
	pg_temp.derived_same(:'q_dset') AS parity_ok;
SELECT 'dset_reads_only',
	dset_stream_reads > 0 AS read_dset_stream,
	lazy_group_reads = 0 AS zero_lazy_reads
FROM sift._test_f2_scope_stream_stats(true);

-- 4. Sparse rollup (dim_a, dim_b) with all-NULL, sparse, and dense float measures
SELECT $$SELECT dim_a, dim_b, count(*), count(sparse_f), sum(sparse_f),
		count(all_null_f), sum(dense_f)
	FROM facts f JOIN dim_pairs p USING (entity_id)
	WHERE p.group_id = 2 AND f.deleted_at IS NULL
	GROUP BY dim_a, dim_b$$ AS q_rollup \gset

SELECT * FROM sift._test_f2_scope_stream_stats(true) \g /dev/null
SELECT 'sparse_rollup_parity',
	pg_temp.derived_uses(pg_temp.derived_plan(:'q_rollup'), 'facts_scope') AS uses_scope,
	pg_temp.derived_same(:'q_rollup') AS parity_ok;
SELECT 'lazy_group_reads_only',
	dset_stream_reads = 0 AS zero_dset_reads,
	lazy_group_reads > 0 AS read_lazy_groups
FROM sift._test_f2_scope_stream_stats(true);

-- 5. Full verification of skipped optional streams via sift.check
SELECT 'check_initial', pg_temp.derived_clean('facts_scope');

-- 6. Incremental refresh with new negative and large 64-bit entity IDs preserves parity and check
INSERT INTO dim_pairs VALUES (-99999999999::bigint, 1), (88888888888::bigint, 2);
INSERT INTO facts VALUES
	(10001, -99999999999::bigint, DATE '2025-04-10', 1, 2, -9.5e150::float8, 42.25::float8, NULL, NULL),
	(10002,  88888888888::bigint, DATE '2025-04-11', 2, 3,  9.5e150::float8, NULL, NULL, NULL);
SELECT * FROM sift.maintain('facts_scope') \g /dev/null

SELECT * FROM sift._test_f2_scope_stream_stats(true) \g /dev/null
SELECT 'post_refresh_scalar',
	pg_temp.derived_same(:'q_scalar') AS scalar_ok,
	pg_temp.derived_same(:'q_days') AS days_ok;
SELECT 'post_refresh_scalar_zero_dset',
	dset_stream_reads = 0 AS zero_dset_reads,
	lazy_group_reads = 0 AS zero_lazy_reads
FROM sift._test_f2_scope_stream_stats(true);

SELECT 'post_refresh_dset_rollup',
	pg_temp.derived_same(:'q_dset') AS dset_ok,
	pg_temp.derived_same(:'q_rollup') AS rollup_ok,
	pg_temp.derived_clean('facts_scope') AS check_ok;

DROP SCHEMA f23_scope_dset_lazy CASCADE;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
