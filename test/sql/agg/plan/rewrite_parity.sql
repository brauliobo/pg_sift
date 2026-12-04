-- Plans and rewrites whose rows once differed from the normal plan's; each statement runs with sift.enable_agg on and off (check_query: differences must be 0).
-- An unnest LEFT JOIN under a preserved dimension: a fact row of an empty or NULL array has a NULL element, which COALESCE turns into its default only where the element is there.
-- A window over parts sorted by its PARTITION BY streams the partitions ascending, NULLs last: a partition key sorted DESC or NULLS FIRST (it copies the direction of the same
-- key in the window's ORDER BY) leaves the statement's ORDER BY to a sort. A row_number() <= N cut groups by its PARTITION BY only when equal keys show alike (1.0 and 1.00 do not).
-- DISTINCT of first_value() is DISTINCT ON only without FETCH ... WITH TIES. A LATERAL UNION of three arms reads the row in each of them.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/agg/check_query.sql

CREATE TABLE dims (id int PRIMARY KEY, label text);
INSERT INTO dims SELECT i, 'd' || i % 3 FROM generate_series(1, 40) i;
CREATE TABLE facts (id int, dim_id int, k int, num numeric, flt float8, g int, h int, v int, arr int[]);
INSERT INTO facts SELECT i, 1 + i % 30, CASE WHEN i % 50 = 0 THEN NULL ELSE i % 37 END, CASE WHEN i % 2 = 0 THEN 1.0 ELSE 1.00 END,
	CASE WHEN i % 2 = 0 THEN '0'::float8 ELSE '-0'::float8 END, i % 3, i % 4, i % 101,
	CASE i % 4 WHEN 0 THEN NULL WHEN 1 THEN '{}' WHEN 2 THEN ARRAY[i % 5, 7] ELSE ARRAY[NULL::int] END
FROM generate_series(1, 20000) i;
CREATE INDEX facts_col ON facts USING sift_col (k, id, dim_id, num, flt, g, h, v, arr) WITH (key_order = 'k');
VACUUM ANALYZE dims, facts;

CREATE TABLE cases (n serial, slug text, q text);
INSERT INTO cases (slug, q) VALUES
	('unnest_default_preserved_dim', $q$SELECT x.v, count(*) AS n FROM dims d LEFT JOIN facts f ON f.dim_id = d.id LEFT JOIN LATERAL (SELECT COALESCE(u, 1) AS v FROM unnest(f.arr) u) x ON true GROUP BY 1$q$),
	('unnest_default_label', $q$SELECT d.label, x.v, count(*) AS n FROM dims d LEFT JOIN facts f ON f.dim_id = d.id LEFT JOIN LATERAL (SELECT COALESCE(u, 1) AS v FROM unnest(f.arr) u) x ON true GROUP BY 1, 2$q$),
	('window_desc_partition', $q$SELECT k, sum(v) OVER (PARTITION BY k ORDER BY k DESC) AS s FROM facts ORDER BY k DESC LIMIT 1$q$),
	('window_nulls_first_partition', $q$SELECT k, sum(v) OVER (PARTITION BY k ORDER BY k NULLS FIRST) AS s FROM facts ORDER BY k NULLS FIRST LIMIT 1$q$),
	('window_asc_partition', $q$SELECT k, sum(v) OVER (PARTITION BY k ORDER BY k) AS s FROM facts ORDER BY k LIMIT 1$q$),
	('cut_numeric_scale', $q$SELECT k::text, v FROM (SELECT num * 1 AS k, id AS v, row_number() OVER (PARTITION BY num * 1 ORDER BY id) rn FROM facts) s WHERE rn <= 4$q$),
	('cut_float_zero_sign', $q$SELECT k::text, v FROM (SELECT flt * 1 AS k, id AS v, row_number() OVER (PARTITION BY flt * 1 ORDER BY id) rn FROM facts) s WHERE rn <= 4$q$),
	('first_value_with_ties', $q$SELECT DISTINCT g, h, first_value(id) OVER (PARTITION BY g, h ORDER BY id) FROM facts ORDER BY g FETCH FIRST 1 ROWS WITH TIES$q$),
	('first_value_limit', $q$SELECT DISTINCT g, h, first_value(id) OVER (PARTITION BY g, h ORDER BY id) FROM facts ORDER BY g, h LIMIT 2$q$),
	('lateral_union_three_arms', $q$SELECT c.x, count(*) AS n, sum(f.v) AS s FROM facts f JOIN LATERAL (SELECT f.g AS x UNION SELECT f.h UNION SELECT f.g + f.h) c ON true GROUP BY 1$q$),
	('lateral_union_two_columns', $q$SELECT c.x, c.y, count(*) AS n FROM facts f JOIN LATERAL (SELECT f.g AS x, f.h AS y UNION SELECT f.h, f.g UNION SELECT 1, f.g UNION SELECT f.g, 1) c ON true GROUP BY 1, 2$q$);
SELECT n, slug, differences FROM cases, check_query(q) ORDER BY n;

DROP TABLE cases, facts, dims;
DROP FUNCTION check_query(text);
