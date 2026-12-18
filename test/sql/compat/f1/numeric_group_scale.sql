-- Format 1 dictionary reads of numeric columns (narrow scaled, 128-bit wide and unconstrained image)
-- on both a sift_col index and a sift_table: display scale, NaN, infinities, high-precision text
-- fallback (>64 digits, scale > 63, large weight), exact sums and grouping match native execution.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
\set VERBOSITY terse
SET sift.test_create_format1 = on;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;

CREATE TABLE facts_idx (
	id int PRIMARY KEY,
	grp int,
	num_narrow numeric(12, 2),
	num_wide numeric(30, 5),
	num_img numeric
);

INSERT INTO facts_idx
SELECT i,
	i % 6,
	CASE
		WHEN i % 41 = 0 THEN NULL
		WHEN i % 37 = 0 THEN 'NaN'::numeric(12, 2)
		ELSE ((i % 200) - 100) / 4.0
	END,
	CASE
		WHEN i % 43 = 0 THEN NULL
		WHEN i % 31 = 0 THEN 'NaN'::numeric(30, 5)
		ELSE (((i % 150) - 75)::numeric * 1000000000000 + (i % 97)) / 100000
	END,
	CASE (i % 16)
		WHEN 0 THEN NULL
		WHEN 1 THEN '1.0'::numeric
		WHEN 2 THEN '1.00'::numeric
		WHEN 3 THEN '1.000'::numeric
		WHEN 4 THEN '0'::numeric
		WHEN 5 THEN '0.00'::numeric
		WHEN 6 THEN '-0.0'::numeric
		WHEN 7 THEN '123.45'::numeric
		WHEN 8 THEN '123.4500'::numeric
		WHEN 9 THEN 'NaN'::numeric
		WHEN 10 THEN 'Infinity'::numeric
		WHEN 11 THEN '-Infinity'::numeric
		WHEN 12 THEN '123456789012345678901234567890123456789012345678901234567890123456789.125'::numeric
		WHEN 13 THEN ('0.' || repeat('0', 68) || '7')::numeric
		WHEN 14 THEN '1e300'::numeric
		ELSE ((i % 50) - 25)::numeric / 8
	END
FROM generate_series(1, 1500) i;

CREATE INDEX facts_idx_col ON facts_idx USING sift_col (id, grp, num_narrow, num_wide, num_img);
VACUUM (FREEZE, ANALYZE) facts_idx;

-- Second batch into the write buffer so scans cross both segment and write-buffer units
INSERT INTO facts_idx
SELECT i,
	i % 6,
	CASE WHEN i % 19 = 0 THEN 'NaN'::numeric(12, 2) ELSE (i % 50) / 4.0 END,
	CASE WHEN i % 23 = 0 THEN 'NaN'::numeric(30, 5) ELSE (i % 40)::numeric(30, 5) / 8 END,
	CASE (i % 8)
		WHEN 0 THEN '1.0000'::numeric
		WHEN 1 THEN 'NaN'::numeric
		WHEN 2 THEN 'Infinity'::numeric
		WHEN 3 THEN '123456789012345678901234567890123456789012345678901234567890123456789.125'::numeric
		WHEN 4 THEN ('0.' || repeat('0', 68) || '7')::numeric
		WHEN 5 THEN '-Infinity'::numeric
		WHEN 6 THEN NULL
		ELSE '123.450'::numeric
	END
FROM generate_series(1501, 1800) i;
ANALYZE facts_idx;

CREATE TABLE facts_tbl (
	id int,
	grp int,
	num_narrow numeric(12, 2),
	num_wide numeric(30, 5),
	num_img numeric
) USING sift_table;

INSERT INTO facts_tbl SELECT * FROM facts_idx WHERE id <= 1500;
SELECT busy FROM sift.table_maintain('facts_tbl');
INSERT INTO facts_tbl SELECT * FROM facts_idx WHERE id > 1500;
ANALYZE facts_tbl;

-- Compare Sift execution against native execution using bidirectional EXCEPT ALL.
CREATE FUNCTION check_parity(q text) RETURNS TABLE (node text, diff_rows bigint) LANGUAGE plpgsql AS $$
DECLARE
	l text;
	p text := '';
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		p := p || l || E'\n';
	END LOOP;
	node := coalesce((regexp_match(p, 'Custom Scan \((Sift [^)]+)\)'))[1], 'none');
	EXECUTE 'CREATE TEMP TABLE _sift_res AS ' || q;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE _nat_res AS ' || q;
	SELECT count(*) INTO diff_rows FROM (
		(SELECT * FROM _sift_res EXCEPT ALL SELECT * FROM _nat_res)
		UNION ALL
		(SELECT * FROM _nat_res EXCEPT ALL SELECT * FROM _sift_res)
	) d;
	DROP TABLE _sift_res, _nat_res;
	RETURN NEXT;
END $$;

-- 1. Format 1 sift_col index: grouping, display scale, NaN, infinities, text-fallback numerics
SELECT * FROM check_parity($$SELECT num_img, count(*) AS cnt FROM facts_idx GROUP BY num_img$$);
SELECT * FROM check_parity($$SELECT num_img::text AS repr, count(*) AS cnt FROM facts_idx GROUP BY num_img::text$$);
SELECT * FROM check_parity($$SELECT grp, count(*) AS cnt, count(num_img) AS nn, count(DISTINCT num_img) AS nd, min(num_img) AS lo, max(num_img) AS hi FROM facts_idx GROUP BY grp$$);
SELECT * FROM check_parity($$SELECT grp, sum(num_img) FILTER (WHERE num_img IS NOT NULL AND num_img <> 'NaN'::numeric AND num_img <> 'Infinity'::numeric AND num_img <> '-Infinity'::numeric) AS fin_sum, sum(num_img) FILTER (WHERE num_img = 'NaN'::numeric) AS nan_sum FROM facts_idx GROUP BY grp$$);
SELECT * FROM check_parity($$SELECT grp, min(scale(num_img)) AS min_s, max(scale(num_img)) AS max_s, count(DISTINCT scale(num_img)) AS n_s FROM facts_idx GROUP BY grp$$);
SELECT * FROM check_parity($$SELECT num_wide, count(*) AS cnt, sum(num_narrow) FILTER (WHERE num_narrow <> 'NaN'::numeric) AS s_narrow FROM facts_idx GROUP BY num_wide$$);
SELECT * FROM check_parity($$SELECT grp, count(num_narrow) AS nn_n, sum(num_narrow) AS sum_n, min(num_narrow) AS min_n, max(num_narrow) AS max_n, count(num_wide) AS nn_w, sum(num_wide) AS sum_w, min(num_wide) AS min_w, max(num_wide) AS max_w FROM facts_idx GROUP BY grp$$);
SELECT * FROM check_parity($$SELECT num_narrow, count(*) AS cnt FROM facts_idx GROUP BY num_narrow$$);

-- Verify exact collapsed group count for equal values with different display scales (1.0/1.00/1.000/1.0000 and 0/0.00/-0.0)
SELECT count(*) AS one_groups, sum(cnt) AS one_rows
FROM (SELECT num_img, count(*) AS cnt FROM facts_idx WHERE num_img = 1 GROUP BY num_img) x;
SELECT count(*) AS zero_groups, sum(cnt) AS zero_rows
FROM (SELECT num_img, count(*) AS cnt FROM facts_idx WHERE num_img = 0 GROUP BY num_img) x;

-- 2. Format 1 sift_table: same numeric scale, NaN, infinity and grouping parity
SELECT * FROM check_parity($$SELECT num_img, count(*) AS cnt FROM facts_tbl GROUP BY num_img$$);
SELECT * FROM check_parity($$SELECT num_img::text AS repr, count(*) AS cnt FROM facts_tbl GROUP BY num_img::text$$);
SELECT * FROM check_parity($$SELECT grp, count(*) AS cnt, count(num_img) AS nn, count(DISTINCT num_img) AS nd, min(num_img) AS lo, max(num_img) AS hi FROM facts_tbl GROUP BY grp$$);
SELECT * FROM check_parity($$SELECT grp, sum(num_img) FILTER (WHERE num_img IS NOT NULL AND num_img <> 'NaN'::numeric AND num_img <> 'Infinity'::numeric AND num_img <> '-Infinity'::numeric) AS fin_sum, sum(num_img) FILTER (WHERE num_img = 'NaN'::numeric) AS nan_sum FROM facts_tbl GROUP BY grp$$);
SELECT * FROM check_parity($$SELECT grp, min(scale(num_img)) AS min_s, max(scale(num_img)) AS max_s, count(DISTINCT scale(num_img)) AS n_s FROM facts_tbl GROUP BY grp$$);
SELECT * FROM check_parity($$SELECT num_wide, count(*) AS cnt, sum(num_narrow) FILTER (WHERE num_narrow <> 'NaN'::numeric) AS s_narrow FROM facts_tbl GROUP BY num_wide$$);
SELECT * FROM check_parity($$SELECT grp, count(num_narrow) AS nn_n, sum(num_narrow) AS sum_n, min(num_narrow) AS min_n, max(num_narrow) AS max_n, count(num_wide) AS nn_w, sum(num_wide) AS sum_w, min(num_wide) AS min_w, max(num_wide) AS max_w FROM facts_tbl GROUP BY grp$$);
SELECT * FROM check_parity($$SELECT num_narrow, count(*) AS cnt FROM facts_tbl GROUP BY num_narrow$$);

-- 3. Repeated rescans via LATERAL to exercise wide-dictionary and txt-buffer reuse across runs
SELECT * FROM check_parity($$SELECT d.g, x.cnt, x.nd, x.hi FROM (SELECT g FROM generate_series(0, 5) g) d, LATERAL (SELECT count(*) AS cnt, count(DISTINCT num_img) AS nd, max(num_img) AS hi FROM facts_idx WHERE grp = d.g) x$$);
SELECT * FROM check_parity($$SELECT d.g, x.cnt, x.nd, x.hi FROM (SELECT g FROM generate_series(0, 5) g) d, LATERAL (SELECT count(*) AS cnt, count(DISTINCT num_img) AS nd, max(num_img) AS hi FROM facts_tbl WHERE grp = d.g) x$$);

DROP FUNCTION check_parity(text);
DROP TABLE facts_tbl;
DROP TABLE facts_idx;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
