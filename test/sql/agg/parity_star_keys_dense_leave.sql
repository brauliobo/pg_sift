\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET work_mem = '64kB';
SET statement_timeout = '4s';
SET enable_seqscan = off;

CREATE TABLE facts (id int, k int, v int);
INSERT INTO facts
SELECT i,
       CASE WHEN i % 29 = 0 THEN NULL WHEN i % 31 = 0 THEN 100000000 ELSE 1 + (i % 25) END,
       i % 97
FROM generate_series(1, 12000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, k, v);
VACUUM (FREEZE, ANALYZE) facts;

-- Analyze dim on a small key span so it enters dense mode, then append
-- 2,500 duplicate k=1 rows + 2..20 + sparse 100000000 to trigger leave_dense during keys_pass.
CREATE TABLE dim (k int, payload int);
INSERT INTO dim SELECT i, i * 10 FROM generate_series(1, 20) i;
ANALYZE dim;
TRUNCATE dim;
INSERT INTO dim SELECT 1, i FROM generate_series(1, 2500) i;
INSERT INTO dim SELECT i, i * 10 FROM generate_series(2, 20) i;
INSERT INTO dim VALUES (100000000, 999);

CREATE FUNCTION pg_temp.star_same(q text) RETURNS TABLE (matching boolean, pushed boolean, nonempty boolean) LANGUAGE plpgsql AS $$
DECLARE want text; got text; plan text;
BEGIN
	SET LOCAL sift.enable_agg = off;
	SET LOCAL enable_seqscan = on;
	SET LOCAL enable_hashjoin = on;
	SET LOCAL enable_mergejoin = on;
	want := sift_helpers.sorted_rows(q);
	SET LOCAL sift.enable_agg = on;
	SET LOCAL enable_seqscan = off;
	SET LOCAL enable_hashjoin = off;
	SET LOCAL enable_mergejoin = off;
	plan := sift_helpers.plan_text(q);
	got := sift_helpers.sorted_rows(q);
	RETURN QUERY SELECT
		got IS NOT DISTINCT FROM want,
		plan ~ 'Custom Scan \(Sift Aggregate\)' AND plan LIKE '%Lookup Joins:%',
		want IS NOT NULL AND want <> '';
END $$;

-- f.k + 0 keeps semi/anti on star lookup (Sift Aggregate) instead of push/hash join.
SELECT 'semi' AS join_kind, * FROM pg_temp.star_same(
	'SELECT f.k % 7 AS g, count(*), sum(f.v) FROM facts f WHERE EXISTS (SELECT 1 FROM dim d WHERE d.k = f.k + 0) GROUP BY 1'
)
UNION ALL
SELECT 'anti', * FROM pg_temp.star_same(
	'SELECT f.k % 7 AS g, count(*), sum(f.v) FROM facts f WHERE NOT EXISTS (SELECT 1 FROM dim d WHERE d.k = f.k + 0) GROUP BY 1'
)
UNION ALL
SELECT 'left', * FROM pg_temp.star_same(
	'SELECT f.k % 7 AS g, count(*), count(d.k), sum(f.v) FROM facts f LEFT JOIN dim d ON d.k = f.k GROUP BY 1'
)
ORDER BY join_kind;

DROP TABLE facts, dim;
DROP EXTENSION pg_sift_helpers, pg_sift;
