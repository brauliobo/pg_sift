-- The rewrites and plans of Sift Aggregate keep PostgreSQL's answer where a collation, a NULL test, an executor parameter, a column order, a DISTINCT ON or a raising expression
-- changes it: each statement is run with the aggregate scan off and on (same), and scan says whether a Sift node answers it.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
-- Format 2: Format 1 tables have no Lookup Joins and no jsonb_typeof in the scan
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
\ir test/common/sql/agg/base.sql

\ir test/common/sql/agg/same.sql

CREATE COLLATION rs_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);

-- IS [NOT] UNKNOWN of a NULL test is a constant unless its argument raises, and NOT of the NULL test of a row is not the IS NOT NULL of the row ((1, NULL) is neither)
CREATE TABLE rs_n (id int, a int, b int) USING sift_table;
INSERT INTO rs_n SELECT i, CASE WHEN i % 3 = 0 THEN NULL ELSE i END, CASE WHEN i % 5 = 0 THEN NULL ELSE i END FROM generate_series(1, 300) i;
ANALYZE rs_n;
SELECT name, runs_in_scan(q) AS scan, same(q) FROM (VALUES
	('is unknown', $$SELECT count(*) FILTER (WHERE (a IS NULL) IS UNKNOWN) AS u, count(*) FILTER (WHERE (a IS NULL) IS NOT UNKNOWN) AS k FROM rs_n$$),
	('is unknown raising', $$SELECT count(*) FILTER (WHERE ((1 / (a - 7)) IS NULL) IS UNKNOWN) AS u FROM rs_n$$),
	('not of a row', $$SELECT count(*) FILTER (WHERE NOT (ROW(a, b) IS NULL)) AS n, sum(id) FILTER (WHERE NOT (ROW(a, b) IS NOT NULL)) AS s FROM rs_n$$)
) v(name, q) ORDER BY 1;

-- a DISTINCT of first_value over the partitions of a window, ordered otherwise than the window partitions (k DESC): the first row of each partition by o, whatever plan dedups
CREATE TABLE rs_fv (k int, o int, v int) USING sift_table;
INSERT INTO rs_fv SELECT i % 7, (i * 37) % 101, i FROM generate_series(1, 700) i;
CREATE INDEX rs_fv_k ON rs_fv (k);
ANALYZE rs_fv;
SELECT name, runs_in_scan(q) AS scan, same(q) FROM (VALUES
	('k desc', $$SELECT DISTINCT k, first_value(v) OVER (PARTITION BY k ORDER BY o) FROM rs_fv ORDER BY k DESC$$),
	('k desc nulls last', $$SELECT DISTINCT k, first_value(v) OVER (PARTITION BY k ORDER BY o DESC) FROM rs_fv ORDER BY k DESC NULLS LAST$$)
) v(name, q) ORDER BY 1;

-- a group key joined to a filtered table of keys: the groups are chosen before they are made (Lookup Joins) only by an equality of the group's collation, and never through a policy
CREATE FUNCTION keyed(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text; BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Lookup Joins' THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;
CREATE TABLE rs_f (k text COLLATE "C", v int) USING sift_table;
INSERT INTO rs_f SELECT CASE WHEN i % 2 = 0 THEN 'a' ELSE 'A' END || (i % 50), i FROM generate_series(1, 20000) i;
CREATE TABLE rs_d (id text COLLATE "C", name text);
INSERT INTO rs_d VALUES ('A1', 'x'), ('a2', 'y');
CREATE TABLE rs_dci (id text COLLATE rs_ci, name text);
INSERT INTO rs_dci VALUES ('A1', 'x'), ('a2', 'y');
CREATE TABLE rs_dp (id text COLLATE "C", name text, tenant text);
INSERT INTO rs_dp VALUES ('A1', 'x', 'other'), ('A3', 'x', 'rs_role');
ALTER TABLE rs_dp ENABLE ROW LEVEL SECURITY;
CREATE POLICY rs_dp_tenant ON rs_dp USING (tenant = current_user);
CREATE ROLE rs_role;
GRANT SELECT ON rs_f, rs_dp TO rs_role;
ANALYZE rs_f, rs_d, rs_dci, rs_dp;
SELECT name, keyed(q), same(q) FROM (VALUES
	('key push', $$SELECT a.k, a.c FROM (SELECT k, count(*) c FROM rs_f GROUP BY k) a JOIN rs_d d ON d.id = a.k WHERE d.name = 'x'$$),
	('key push ci column', $$SELECT a.k, a.c FROM (SELECT k, count(*) c FROM rs_f GROUP BY k) a JOIN rs_dci d ON d.id = a.k WHERE d.name = 'x'$$),
	('key push ci group', $$SELECT a.k, a.c FROM (SELECT k COLLATE rs_ci AS k, count(*) c FROM rs_f GROUP BY 1) a JOIN rs_dci d ON d.id = a.k WHERE d.name = 'x'$$),
	('key push ci group as C', $$SELECT a.k, a.c FROM (SELECT k COLLATE rs_ci AS k, count(*) c FROM rs_f GROUP BY 1) a JOIN rs_d d ON d.id = a.k COLLATE "C" WHERE d.name = 'x'$$)
) v(name, q) ORDER BY 1;
SET ROLE rs_role;
SELECT name, keyed(q), same(q) FROM (VALUES
	('key push policy', $$SELECT a.k, a.c FROM (SELECT k, count(*) c FROM rs_f GROUP BY k) a JOIN rs_dp d ON d.id = a.k WHERE d.name = 'x'$$)
) v(name, q);
RESET ROLE;

-- a window partitioned in a nondeterministic collation over groups the scan sorts in another, or by an expression of the key: 'a' and 'A' stay one partition
CREATE TABLE rs_w (k text COLLATE "C", v int) USING sift_table;
INSERT INTO rs_w SELECT (ARRAY['A', 'B', 'a', 'b', NULL])[1 + i % 5], i FROM generate_series(1, 400) i;
ANALYZE rs_w;
SELECT name, runs_in_scan(q) AS scan, same(q) FROM (VALUES
	('window ci over C', $$SELECT * FROM (SELECT k, sum(v), count(*) OVER (PARTITION BY k COLLATE rs_ci) FROM rs_w GROUP BY k) w ORDER BY k$$),
	('window ci by expr', $$SELECT * FROM (SELECT k, sum(v), count(*) OVER (PARTITION BY k COLLATE rs_ci) FROM rs_w GROUP BY k) w ORDER BY coalesce(k, 'a') COLLATE rs_ci$$),
	('window ci by case', $$SELECT * FROM (SELECT k, sum(v), count(*) OVER (PARTITION BY k COLLATE rs_ci) FROM rs_w GROUP BY k) w
		ORDER BY (CASE WHEN k COLLATE "C" = 'A' THEN 'x' ELSE 'z' END) COLLATE rs_ci$$)
) v(name, q) ORDER BY 1;
-- the ORDER BY an expression of the key is a Sort above the window, never one the scan's groups stand for below it
CREATE FUNCTION sorted_above_window(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text; sorted bool := false;
BEGIN
	PERFORM set_config(s, 'off', true) FROM unnest(ARRAY['enable_seqscan', 'enable_indexscan', 'enable_bitmapscan', 'enable_indexonlyscan']) s;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'WindowAgg' THEN RETURN sorted; END IF;
		sorted := sorted OR l ~ 'Sort Key: .*COALESCE';
	END LOOP;
	RETURN false;
END $$;
SELECT sorted_above_window($$SELECT * FROM (SELECT k, sum(v), count(*) OVER (PARTITION BY k COLLATE rs_ci) FROM rs_w GROUP BY k) w ORDER BY coalesce(k, 'a') COLLATE rs_ci$$) AS window_ci_by_expr;

-- GROUP BY the partition key in a collation whose equal values span partitions: each group is made over every partition
CREATE TABLE rs_p (k text COLLATE rs_ci, v int) PARTITION BY LIST (k COLLATE "C");
CREATE TABLE rs_p1 PARTITION OF rs_p FOR VALUES IN ('a') USING sift_table;
CREATE TABLE rs_p2 PARTITION OF rs_p FOR VALUES IN ('A') USING sift_table;
INSERT INTO rs_p SELECT CASE WHEN i % 2 = 0 THEN 'a' ELSE 'A' END, i % 13 FROM generate_series(1, 260) i;
ANALYZE rs_p;
SELECT name, runs_in_scan(q) AS scan, same(q) FROM (VALUES
	('distinct per key', $$SELECT k COLLATE "C" AS k, count(*), count(DISTINCT v) FROM rs_p GROUP BY k$$)
) v(name, q);

-- a stored generated column of a partition whose columns are in another order than its partitioned table's; rows enough for the scan to be cheaper, as PostgreSQL 18.6 ranks
-- the disabled scan of the lone partition by its cost alone
CREATE TABLE rs_g (id int, x int, g int GENERATED ALWAYS AS (x * 2) STORED) PARTITION BY RANGE (id);
CREATE TABLE rs_g1 (g int GENERATED ALWAYS AS (x * 2) STORED, x int, id int) USING sift_table;
ALTER TABLE rs_g ATTACH PARTITION rs_g1 FOR VALUES FROM (0) TO (100000);
INSERT INTO rs_g (id, x) SELECT i, i % 17 FROM generate_series(1, 20000) i;
ANALYZE rs_g;
SELECT name, runs_in_scan(q) AS scan, same(q) FROM (VALUES
	('generated expr', $$SELECT sum(x * 2), sum(id), count(*) FROM rs_g$$),
	('generated group', $$SELECT x * 2 AS g2, count(*) FROM rs_g GROUP BY 1$$)
) v(name, q) ORDER BY 1;

-- = ANY of an array an outer row gives: the partitions of each row, not those of the first
CREATE TABLE rs_pp (k int, v int) PARTITION BY LIST (k);
CREATE TABLE rs_pp1 PARTITION OF rs_pp FOR VALUES IN (1);
CREATE TABLE rs_pp2 PARTITION OF rs_pp FOR VALUES IN (2);
CREATE TABLE rs_pp3 PARTITION OF rs_pp FOR VALUES IN (3);
INSERT INTO rs_pp SELECT 1 + i % 3, i FROM generate_series(1, 300) i;
CREATE INDEX rs_pp_col ON rs_pp USING sift_col (k, v);
CREATE TABLE rs_o (id int, keys int[]);
INSERT INTO rs_o VALUES (1, '{1}'), (2, '{2,3}'), (3, '{3}'), (4, NULL);
ANALYZE rs_pp, rs_o;
SELECT name, runs_in_scan(q) AS scan, same(q) FROM (VALUES
	('correlated any', $$SELECT o.id, (SELECT count(*) FROM rs_pp p WHERE p.k = ANY (o.keys)) FROM rs_o o$$),
	('lateral any', $$SELECT o.id, s.c FROM rs_o o CROSS JOIN LATERAL (SELECT count(*) c, sum(v) s FROM rs_pp WHERE k = ANY (o.keys)) s$$)
) v(name, q) ORDER BY 1;

-- a WHERE of a group moved to HAVING would make the aggregate read the rows of the groups it drops: none may raise
CREATE TABLE rs_h (k int, v int) USING sift_table;
INSERT INTO rs_h SELECT i % 5, CASE WHEN i % 5 = 4 THEN 0 ELSE i END FROM generate_series(1, 100) i;
CREATE TABLE rs_hk (k int);
INSERT INTO rs_hk VALUES (2);
ANALYZE rs_h, rs_hk;
SELECT name, runs_in_scan(q) AS scan, same(q) FROM (VALUES
	('raising aggregate', $$SELECT k, sum(100 / v) FROM rs_h WHERE k = (SELECT max(k) FROM rs_hk WHERE rs_hk.k = rs_h.k) GROUP BY k$$)
) v(name, q);

-- jsonb_typeof compared in a nondeterministic collation: 'NUMBER' is 'number'
CREATE TABLE rs_j (id int, doc jsonb) USING sift_table;
INSERT INTO rs_j SELECT i, CASE WHEN i % 2 = 0 THEN jsonb_build_object('x', i) ELSE jsonb_build_object('x', 'n' || i) END FROM generate_series(1, 100) i;
ANALYZE rs_j;
SELECT name, runs_in_scan(q) AS scan, same(q) FROM (VALUES
	('typeof ci', $$SELECT count(*) FROM rs_j WHERE jsonb_typeof(doc -> 'x') = 'NUMBER' COLLATE rs_ci$$),
	('typeof in ci', $$SELECT count(*) FROM rs_j WHERE jsonb_typeof(doc -> 'x') COLLATE rs_ci IN ('NUMBER', 'BOOLEAN')$$)
) v(name, q) ORDER BY 1;

-- a FROM-less statement and a Top-N of a sub-select of the scan
SELECT name, runs_in_scan(q) AS scan, same(q) FROM (VALUES
	('no table', $$SELECT 1 AS one ORDER BY 1 LIMIT 1$$),
	('scalar sub-select', $$SELECT (SELECT count(*) FROM rs_n) AS c ORDER BY 1 LIMIT 1$$)
) v(name, q) ORDER BY 1;

-- a numeric of a typmod holds no infinity, so a sum of it is a finite factor
SELECT 'Infinity'::numeric(10, 2);

DROP TABLE rs_n, rs_fv, rs_f, rs_d, rs_dci, rs_dp, rs_w, rs_p, rs_g, rs_pp, rs_o, rs_h, rs_hk, rs_j;
DROP COLLATION rs_ci;
DROP FUNCTION same(text), runq(text, bool), pushed(text), outcome(text, bool), runs_in_scan(text), keyed(text), sorted_above_window(text);
DROP ROLE rs_role;
