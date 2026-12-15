-- RC9 Storage Consolidation Lane S3 + S5:
-- Format 2.4 compact PAG2 cells, small-set / inline distinct encoding,
-- SEC_PREAGG_ROLLUP compression, part-grain packed distincts, and BPR-ceiling gates.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE FUNCTION s3_except_cnt(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
	diff_ab bigint;
	diff_ba bigint;
BEGIN
	PERFORM set_config('enable_seqscan', 'off', true);
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE format('CREATE TEMP TABLE _s3_idx ON COMMIT DROP AS %s', q);

	PERFORM set_config('enable_seqscan', 'on', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE format('CREATE TEMP TABLE _s3_heap ON COMMIT DROP AS %s', q);

	SELECT count(*) INTO diff_ab FROM (SELECT * FROM _s3_idx EXCEPT ALL SELECT * FROM _s3_heap) x;
	SELECT count(*) INTO diff_ba FROM (SELECT * FROM _s3_heap EXCEPT ALL SELECT * FROM _s3_idx) x;
	DROP TABLE _s3_idx, _s3_heap;
	RETURN diff_ab + diff_ba;
END $$;

-- 1. Generic dim_entities + facts workload (ZSTD and LZ4 BPR gates + sentinel map groups)
CREATE TABLE dim_entities (
	entity_id int PRIMARY KEY,
	region text NOT NULL,
	tier int NOT NULL
);

INSERT INTO dim_entities
SELECT e, 'r' || (e % 8), (e % 4) + 1
FROM generate_series(1, 200) e;

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	cat int,
	ts date NOT NULL,
	val int NOT NULL,
	score double precision NOT NULL,
	user_id int NOT NULL,
	metrics jsonb NOT NULL
);

INSERT INTO facts
SELECT
	i,
	(i % 200) + 1,
	CASE WHEN i % 29 = 0 THEN NULL ELSE i % 10 END,
	DATE '2025-01-01' + (i % 120),
	(i * 13) % 500 - 100,
	((i * 17) % 100)::double precision / 10.0,
	(i % 25) + 1000,
	CASE WHEN i % 5 = 0 THEN '{}'::jsonb
	     ELSE jsonb_build_object('k' || (i % 6), (i % 10) + 1)
	END
FROM generate_series(1, 20000) i;

-- 1a. Inline sift_col preagg with ZSTD
CREATE INDEX facts_col_zstd ON facts USING sift_col (id, entity_id, cat, ts, val, score, user_id, metrics)
	WITH (compression = 'zstd',
		  preagg = 'cube(entity_id, cat: val, score; distinct(user_id))');

SELECT count(*) AS zstd_check_problems FROM sift.check('facts_col_zstd');

SELECT
	sec_tag,
	version >= 5 AS compact_ver,
	compressed,
	stored_bytes < raw_bytes AS shrunk,
	round(stored_bytes::numeric / total_rows, 3) <= 2.500 AS preagg_bpr_ok,
	round(pg_relation_size('facts_col_zstd')::numeric / 20000, 3) <= 25.000 AS total_bpr_ok
FROM sift._test_f2_preagg_storage_breakdown('facts_col_zstd');

SELECT s3_except_cnt(
	'SELECT entity_id, cat, count(*) AS c, sum(val) AS sv, min(val) AS mnv, max(val) AS mxv, count(DISTINCT user_id) AS du FROM facts GROUP BY entity_id, cat'
) AS zstd_cube_diff;

SELECT s3_except_cnt(
	'SELECT cat, count(*) AS c, sum(val) AS sv, count(DISTINCT user_id) AS du FROM facts GROUP BY cat'
) AS zstd_cat_diff;

-- 1b. Inline sift_col preagg with LZ4
CREATE INDEX facts_col_lz4 ON facts USING sift_col (id, entity_id, cat, ts, val, score, user_id, metrics)
	WITH (compression = 'lz4',
		  preagg = 'cube(entity_id, cat: val, score; distinct(user_id))');

SELECT count(*) AS lz4_check_problems FROM sift.check('facts_col_lz4');

SELECT
	sec_tag,
	version >= 5 AS compact_ver,
	compressed,
	stored_bytes < raw_bytes AS shrunk,
	round(stored_bytes::numeric / total_rows, 3) <= 3.500 AS preagg_bpr_ok,
	round(pg_relation_size('facts_col_lz4')::numeric / 20000, 3) <= 30.000 AS total_bpr_ok
FROM sift._test_f2_preagg_storage_breakdown('facts_col_lz4');

-- 2. Standalone sift_preagg with granularity = 'part' (SEC_PREAGG_ROLLUP compression + part-grain packed distincts)
CREATE INDEX facts_pa_part ON facts USING sift_preagg (cat) INCLUDE (val, user_id)
	WITH (granularity = 'part');

SELECT count(*) AS pa_part_check_problems FROM sift.check('facts_pa_part');

SELECT
	sec_tag,
	version >= 5 AS compact_ver,
	compressed,
	stored_bytes < raw_bytes AS shrunk,
	round(stored_bytes::numeric / greatest(total_rows, 1), 3) <= 2.000 AS pa_bpr_ok
FROM sift._test_f2_preagg_storage_breakdown('facts_pa_part')
ORDER BY sec_tag;

SELECT s3_except_cnt(
	'SELECT cat, count(*) AS c, sum(val) AS sv, count(DISTINCT user_id) AS du FROM facts GROUP BY cat'
) AS pa_part_diff;

-- 3. Exact-set boundaries: 1 (inline), 64 (small max), 65 (packed delta), 8192 (packed max), 8193 (overflow)
CREATE TABLE facts_bounds (
	id int PRIMARY KEY,
	grp int NOT NULL,
	dk int NOT NULL,
	v int NOT NULL
);

INSERT INTO facts_bounds
SELECT row_number() OVER (), grp, dk, dk % 100
FROM (
	SELECT 1 AS grp, 42 AS dk
	UNION ALL
	SELECT 2 AS grp, g AS dk FROM generate_series(1, 64) g
	UNION ALL
	SELECT 3 AS grp, g AS dk FROM generate_series(1, 65) g
	UNION ALL
	SELECT 4 AS grp, g AS dk FROM generate_series(1, 8192) g
	UNION ALL
	SELECT 5 AS grp, g AS dk FROM generate_series(1, 8193) g
) s;

CREATE INDEX facts_bounds_col ON facts_bounds USING sift_col (id, grp, dk, v)
	WITH (preagg = 'cube(grp: v; distinct(dk))');

CREATE INDEX facts_bounds_pa_part ON facts_bounds USING sift_preagg (grp) INCLUDE (v, dk)
	WITH (granularity = 'part');

SELECT count(*) AS bounds_col_check FROM sift.check('facts_bounds_col');
SELECT count(*) AS bounds_pa_check FROM sift.check('facts_bounds_pa_part');

SELECT
	sec_tag,
	version >= 5 AS compact_ver,
	compressed,
	round(stored_bytes::numeric / greatest(total_rows, 1), 3) <= 4.000 AS bounds_bpr_ok
FROM sift._test_f2_preagg_storage_breakdown('facts_bounds_pa_part')
ORDER BY sec_tag;

SELECT s3_except_cnt(
	'SELECT grp, count(*) AS c, sum(v) AS sv, count(DISTINCT dk) AS d FROM facts_bounds GROUP BY grp'
) AS bounds_parity_diff;

-- Verify delta subtraction on inline singleton (grp=1) and small compact set (grp=2, 64 distincts)
DELETE FROM facts_bounds WHERE (grp = 1 AND dk = 42) OR (grp = 2 AND dk IN (1, 32, 64));

SELECT s3_except_cnt(
	'SELECT grp, count(*) AS c, sum(v) AS sv, count(DISTINCT dk) AS d FROM facts_bounds GROUP BY grp'
) AS bounds_after_delete_diff;

SELECT count(*) AS quarantine_rows FROM sift.quarantine;

DROP TABLE facts_bounds, facts, dim_entities;
DROP FUNCTION s3_except_cnt(text);
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
