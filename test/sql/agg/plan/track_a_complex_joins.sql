-- Complex OLAP joins at the default cost mode: a snowflake written in either FROM order, range joins of a point of the fact row and the periods of a dimension
-- (<@, @>, paired bounds, LEFT, with an equality key), and shared CTEs that read shared CTEs. Each query answers the same rows with the extension on and off.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = off;

CREATE TABLE ta_f (id int, d1_id int, d date, n int, k int, v int) WITH (autovacuum_enabled = false);
INSERT INTO ta_f SELECT g, g % 40, CASE WHEN g % 13 = 0 THEN NULL ELSE date '2024-01-01' + g % 60 END, CASE WHEN g % 17 = 0 THEN NULL ELSE g % 100 END, g % 3, g % 7
FROM generate_series(1, 20000) g;
CREATE INDEX ta_f_col ON ta_f USING sift_col (id, d1_id, d, n, k, v);
CREATE TABLE ta_d1 (id int PRIMARY KEY, d2_id int, name text);
INSERT INTO ta_d1 SELECT g, g % 5, 'n' || g FROM generate_series(0, 39) g;
CREATE TABLE ta_d2 (id int PRIMARY KEY, region text);
INSERT INTO ta_d2 SELECT g, 'r' || (g % 3) FROM generate_series(0, 4) g;
CREATE TABLE ta_p (label text, k int, r daterange, lo int, hi int);
INSERT INTO ta_p VALUES ('a', 0, '[2024-01-05,2024-01-10)', 10, 20), ('a', 1, '[2024-01-08,2024-01-20)', 15, 15), ('b', 2, '[2024-01-15,2024-01-25]', 30, 20),
	('c', 0, NULL, NULL, 50), ('d', 1, 'empty', 60, NULL), ('e', 2, '(2024-02-10,)', 90, 2147483647), ('f', 0, '(,2024-01-02]', -5, 0),
	('g', 1, '[2024-01-30,2024-01-30]', 2147483647, 2147483647);
VACUUM (FREEZE, ANALYZE) ta_f;
ANALYZE ta_d1, ta_d2, ta_p;

-- the rows of the query with the extension on and off, how many differ, and whether an aggregate scan answered it
CREATE FUNCTION ta_check(q text) RETURNS TABLE (n bigint, diff bigint, sift bool) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'CREATE TEMP TABLE r_on ON COMMIT DROP AS ' || q;
	sift := false;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		sift := sift OR l ~ 'Custom Scan \(Sift';
	END LOOP;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE r_off ON COMMIT DROP AS ' || q;
	SELECT count(*) INTO n FROM r_on;
	SELECT count(*) INTO diff FROM ((TABLE r_on EXCEPT ALL TABLE r_off) UNION ALL (TABLE r_off EXCEPT ALL TABLE r_on)) x;
	DROP TABLE r_on, r_off;
	RETURN NEXT;
END $$;

-- the lines of the plan of the query
CREATE FUNCTION ta_plan(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$ BEGIN RETURN QUERY EXECUTE 'EXPLAIN (COSTS OFF) ' || q; END $$;

-- 1. a snowflake (fact -> d1 -> d2) in the order of its joins and reversed
BEGIN;
SELECT 'snowflake' AS q, * FROM ta_check($$SELECT d2.region, count(*), sum(f.v) FROM ta_f f JOIN ta_d1 d1 ON f.d1_id = d1.id JOIN ta_d2 d2 ON d1.d2_id = d2.id GROUP BY 1$$);
SELECT 'snowflake reversed' AS q, * FROM ta_check($$SELECT d2.region, count(*), sum(f.v) FROM ta_d2 d2 JOIN ta_d1 d1 ON d1.d2_id = d2.id JOIN ta_f f ON f.d1_id = d1.id GROUP BY 1$$);
SELECT 'snowflake reversed, d2 filter' AS q, * FROM ta_check($$SELECT d1.name, sum(f.v) FROM ta_d2 d2, ta_d1 d1, ta_f f WHERE f.d1_id = d1.id AND d1.d2_id = d2.id AND d2.region <> 'r1' GROUP BY 1$$);
SELECT 'LEFT JOIN of a join' AS q, * FROM ta_check($$SELECT d2.region, count(*) AS c, count(d1.id) AS cd FROM ta_f f LEFT JOIN (ta_d1 d1 JOIN ta_d2 d2 ON d1.d2_id = d2.id AND d2.region <> 'r0') ON f.d1_id = d1.id GROUP BY 1$$);
SELECT 'LEFT JOIN of a join, many rows' AS q, * FROM ta_check($$SELECT d2.region, count(*) AS c, sum(f.v) AS s FROM ta_f f LEFT JOIN (ta_d1 d1 JOIN ta_d2 d2 ON d1.d2_id % 2 = d2.id % 2) ON f.d1_id = d1.id AND f.k = d2.id GROUP BY 1$$);
SELECT 'LEFT JOIN of a join, IS NULL' AS q, * FROM ta_check($$SELECT f.k, count(*) FROM ta_f f LEFT JOIN (ta_d1 d1 JOIN ta_d2 d2 ON d1.d2_id = d2.id) ON f.d1_id = d1.id AND d2.region = 'r1' WHERE d2.region IS NULL GROUP BY 1$$);
SELECT 'LEFT JOIN placeholder' AS q, * FROM ta_check($$SELECT s.tag, count(*) FROM ta_d2 d2 JOIN ta_d1 d1 ON d1.d2_id = d2.id RIGHT JOIN ta_f f ON f.d1_id = d1.id LEFT JOIN (SELECT id, 'x'::text AS tag FROM ta_d2) s ON s.id = d1.d2_id GROUP BY 1$$);
SELECT 'non-unique snowflake key' AS q, * FROM ta_check($$SELECT d2.region, count(*) FROM ta_d2 d2 JOIN ta_d1 d1 ON d1.d2_id % 2 = d2.id % 2 JOIN ta_f f ON f.d1_id = d1.id GROUP BY 1$$);
COMMIT;
EXPLAIN (COSTS OFF) SELECT d2.region, count(*), sum(f.v) FROM ta_d2 d2 JOIN ta_d1 d1 ON d1.d2_id = d2.id JOIN ta_f f ON f.d1_id = d1.id GROUP BY 1;

-- 2. range joins: the period holds the date of the row, written either way; paired bounds; LEFT; an equality key with the period; NULL, empty and unbounded periods
BEGIN;
SELECT 'f.d <@ p.r' AS q, * FROM ta_check($$SELECT p.label, count(*), sum(f.v) FROM ta_f f JOIN ta_p p ON f.d <@ p.r GROUP BY 1$$);
SELECT 'p.r @> f.d' AS q, * FROM ta_check($$SELECT p.label, count(*), sum(f.v) FROM ta_f f JOIN ta_p p ON p.r @> f.d GROUP BY 1$$);
SELECT 'VALUES @>' AS q, * FROM ta_check($$SELECT p.label, count(*) FROM ta_f f JOIN (VALUES ('x', daterange('2024-01-01', '2024-01-31')), ('y', daterange('2024-01-20', NULL, '[]')), ('z', NULL::daterange)) p(label, r) ON p.r @> f.d GROUP BY 1$$);
SELECT 'VALUES <@ WHERE' AS q, * FROM ta_check($$SELECT p.label, sum(f.v) FROM ta_f f, (VALUES ('x', daterange('2024-01-03', '2024-01-04', '[]')), ('y', 'empty'::daterange)) p(label, r) WHERE f.d <@ p.r GROUP BY 1$$);
SELECT 'n >= lo AND n < hi' AS q, * FROM ta_check($$SELECT p.label, count(*), sum(f.v) FROM ta_f f JOIN ta_p p ON f.n >= p.lo AND f.n < p.hi GROUP BY 1$$);
SELECT 'n BETWEEN lo AND hi' AS q, * FROM ta_check($$SELECT p.label, count(*), sum(f.v) FROM ta_f f JOIN ta_p p ON f.n BETWEEN p.lo AND p.hi GROUP BY 1$$);
SELECT 'lo < n AND hi >= n' AS q, * FROM ta_check($$SELECT p.label, count(*) FROM ta_f f JOIN ta_p p ON p.lo < f.n AND p.hi >= f.n GROUP BY 1$$);
SELECT 'LEFT <@' AS q, * FROM ta_check($$SELECT p.label, count(*) AS c, count(p.r) AS cr, sum(f.v) FROM ta_f f LEFT JOIN ta_p p ON f.d <@ p.r GROUP BY 1$$);
SELECT 'LEFT @> VALUES' AS q, * FROM ta_check($$SELECT p.label, count(*) FROM ta_f f LEFT JOIN (VALUES ('x', daterange('2024-01-01', '2024-01-10')), ('y', NULL)) p(label, r) ON p.r @> f.d GROUP BY 1$$);
SELECT 'LEFT BETWEEN' AS q, * FROM ta_check($$SELECT p.label, count(*), sum(f.n) FROM ta_f f LEFT JOIN ta_p p ON f.n BETWEEN p.lo AND p.hi GROUP BY 1$$);
SELECT 'EXISTS BETWEEN' AS q, * FROM ta_check($$SELECT f.k, count(*) FROM ta_f f WHERE EXISTS (SELECT FROM ta_p p WHERE f.n BETWEEN p.lo AND p.hi) GROUP BY 1$$);
SELECT 'NOT EXISTS bounds' AS q, * FROM ta_check($$SELECT f.k, count(*) FROM ta_f f WHERE NOT EXISTS (SELECT FROM ta_p p WHERE f.n > p.lo AND f.n <= p.hi) GROUP BY 1$$);
SELECT 'RIGHT BETWEEN' AS q, * FROM ta_check($$SELECT p.label, count(f.id), sum(f.v) FROM ta_f f RIGHT JOIN ta_p p ON f.n BETWEEN p.lo AND p.hi GROUP BY 1$$);
SELECT 'equi + range' AS q, * FROM ta_check($$SELECT p.label, count(*), sum(f.v) FROM ta_f f JOIN ta_p p ON f.k = p.k AND p.r @> f.d GROUP BY 1$$);
SELECT 'equi + bounds' AS q, * FROM ta_check($$SELECT p.label, count(*) FROM ta_f f JOIN ta_p p ON p.k = f.k AND f.n >= p.lo AND f.n <= p.hi GROUP BY 1$$);
COMMIT;
EXPLAIN (COSTS OFF) SELECT p.label, count(*) FROM ta_f f JOIN ta_p p ON p.r @> f.d GROUP BY 1;
EXPLAIN (COSTS OFF) SELECT p.label, count(*) FROM ta_f f JOIN ta_p p ON f.n BETWEEN p.lo AND p.hi GROUP BY 1;
EXPLAIN (COSTS OFF) SELECT p.label, count(*) FROM ta_f f LEFT JOIN ta_p p ON f.d <@ p.r GROUP BY 1;

-- 3. a shared CTE read by a shared CTE (c1 -> c2, each read twice), three levels, and CTEs whose copy raises or is volatile
BEGIN;
SELECT 'diamond' AS q, * FROM ta_check($$WITH c1 AS (SELECT k, d1_id, v FROM ta_f WHERE v > 1), c2 AS (SELECT k, sum(v) AS s FROM c1 GROUP BY k)
	SELECT a.k, a.s, b.s AS bs, (SELECT count(*) FROM c1 WHERE c1.k = a.k) FROM c2 a JOIN c2 b ON a.k = b.k$$);
SELECT 'diamond of aggregates' AS q, * FROM ta_check($$WITH c1 AS (SELECT d1_id, sum(v) AS s FROM ta_f GROUP BY d1_id), c2 AS (SELECT x.d1_id, x.s + y.s AS t FROM c1 x JOIN c1 y USING (d1_id))
	SELECT (SELECT sum(t) FROM c2) AS s, (SELECT max(t) FROM c2) AS m$$);
SELECT 'three levels' AS q, * FROM ta_check($$WITH c1 AS (SELECT k, v FROM ta_f), c2 AS (SELECT a.k, a.v FROM c1 a UNION ALL SELECT b.k, b.v FROM c1 b),
	c3 AS (SELECT a.k, a.v FROM c2 a UNION ALL SELECT b.k, b.v FROM c2 b) SELECT (SELECT count(*) FROM c3) AS c, (SELECT sum(v) FROM c3) AS s$$);
SELECT 'volatile' AS q, * FROM ta_check($$WITH c1 AS (SELECT k, random() AS r FROM ta_f), c2 AS (SELECT k, count(*) FILTER (WHERE r < 0.5) AS c FROM c1 GROUP BY k)
	SELECT a.k FROM c2 a JOIN c2 b USING (k) WHERE a.c = b.c$$);
COMMIT;
EXPLAIN (COSTS OFF) WITH c1 AS (SELECT k, d1_id, v FROM ta_f WHERE v > 1), c2 AS (SELECT k, sum(v) AS s FROM c1 GROUP BY k)
	SELECT a.k, a.s, b.s FROM c2 a JOIN c2 b ON a.k = b.k JOIN (SELECT k, count(*) FROM c1 GROUP BY k) x ON x.k = a.k;
-- the copy of c1 divides by zero on one row: both plans raise it
SET sift.enable_agg = on;
WITH c1 AS (SELECT k, 10 / (id - 777) AS q FROM ta_f), c2 AS (SELECT k, sum(q) AS s FROM c1 GROUP BY k) SELECT a.k, a.s FROM c2 a JOIN c2 b USING (k) JOIN c1 USING (k);
SET sift.enable_agg = off;
WITH c1 AS (SELECT k, 10 / (id - 777) AS q FROM ta_f), c2 AS (SELECT k, sum(q) AS s FROM c1 GROUP BY k) SELECT a.k, a.s FROM c2 a JOIN c2 b USING (k) JOIN c1 USING (k);
-- c2 over that c1 is read twice too: it stays a copy, so that neither a filter on its group key nor an aggregate the statement drops skips the division of c1
SET sift.enable_agg = on;
WITH c1 AS (SELECT k, 10 / (id - 777) AS q FROM ta_f), c2 AS (SELECT k, sum(q) AS s, count(*) AS c FROM c1 GROUP BY k)
	SELECT a.k, a.s FROM c2 a JOIN c2 b ON a.k = b.k JOIN (SELECT k, sum(q) AS t FROM c1 GROUP BY k) x ON x.k = a.k WHERE a.k = -999;
WITH c1 AS (SELECT k, 10 / (id - 777) AS q FROM ta_f), c2 AS (SELECT k, sum(q) AS s, count(*) AS c FROM c1 GROUP BY k)
	SELECT a.k, a.c, b.c FROM c2 a JOIN c2 b ON a.k = b.k JOIN (SELECT k, sum(q) AS t FROM c1 GROUP BY k) x ON x.k = a.k;
SET sift.enable_agg = off;
WITH c1 AS (SELECT k, 10 / (id - 777) AS q FROM ta_f), c2 AS (SELECT k, sum(q) AS s, count(*) AS c FROM c1 GROUP BY k)
	SELECT a.k, a.s FROM c2 a JOIN c2 b ON a.k = b.k JOIN (SELECT k, sum(q) AS t FROM c1 GROUP BY k) x ON x.k = a.k WHERE a.k = -999;
WITH c1 AS (SELECT k, 10 / (id - 777) AS q FROM ta_f), c2 AS (SELECT k, sum(q) AS s, count(*) AS c FROM c1 GROUP BY k)
	SELECT a.k, a.c, b.c FROM c2 a JOIN c2 b ON a.k = b.k JOIN (SELECT k, sum(q) AS t FROM c1 GROUP BY k) x ON x.k = a.k;
-- c1 read once by a c2 read once, and by a grouped sub-select: PostgreSQL inlines c2 and keeps c1 a copy, whose division a filter on the key or a dropped sum does not skip
SET sift.enable_agg = on;
WITH c1 AS (SELECT k, 10 / (id - 777) AS q FROM ta_f), c2 AS (SELECT k, sum(q) AS s, count(*) AS c FROM c1 GROUP BY k)
	SELECT a.k, a.s, x.t FROM c2 a JOIN (SELECT k, sum(q) AS t FROM c1 GROUP BY k) x ON x.k = a.k WHERE a.k = -999;
WITH c1 AS (SELECT k, 10 / (id - 777) AS q FROM ta_f), c2 AS (SELECT k, sum(q) AS s, count(*) AS c FROM c1 GROUP BY k)
	SELECT a.k, a.c, x.c FROM c2 a JOIN (SELECT k, count(*) AS c FROM c1 GROUP BY k) x ON x.k = a.k;
SET sift.enable_agg = off;
WITH c1 AS (SELECT k, 10 / (id - 777) AS q FROM ta_f), c2 AS (SELECT k, sum(q) AS s, count(*) AS c FROM c1 GROUP BY k)
	SELECT a.k, a.s, x.t FROM c2 a JOIN (SELECT k, sum(q) AS t FROM c1 GROUP BY k) x ON x.k = a.k WHERE a.k = -999;
WITH c1 AS (SELECT k, 10 / (id - 777) AS q FROM ta_f), c2 AS (SELECT k, sum(q) AS s, count(*) AS c FROM c1 GROUP BY k)
	SELECT a.k, a.c, x.c FROM c2 a JOIN (SELECT k, count(*) AS c FROM c1 GROUP BY k) x ON x.k = a.k;
-- c2 AS NOT MATERIALIZED read twice reads c1 once, and a sub-select in VALUES reads c1 again without its division: c1 stays a copy that divides by zero
SET sift.enable_agg = on;
SELECT string_agg(l, E'\n') ~ 'CTE c1' AS c1_a_copy
FROM ta_plan($q$WITH c1 AS (SELECT k, 10 / (id - 777) AS q FROM ta_f), c2 AS NOT MATERIALIZED (SELECT sum(q) AS s FROM c1)
	SELECT a.s, b.s, v.n FROM c2 a, c2 b, (VALUES ((SELECT count(*) FROM c1))) v(n) WHERE v.n < 0$q$) l;
WITH c1 AS (SELECT k, 10 / (id - 777) AS q FROM ta_f), c2 AS NOT MATERIALIZED (SELECT sum(q) AS s FROM c1)
	SELECT a.s, b.s, v.n FROM c2 a, c2 b, (VALUES ((SELECT count(*) FROM c1))) v(n) WHERE v.n < 0;
SET sift.enable_agg = off;
WITH c1 AS (SELECT k, 10 / (id - 777) AS q FROM ta_f), c2 AS NOT MATERIALIZED (SELECT sum(q) AS s FROM c1)
	SELECT a.s, b.s, v.n FROM c2 a, c2 b, (VALUES ((SELECT count(*) FROM c1))) v(n) WHERE v.n < 0;
RESET sift.enable_agg;
-- the same chain without the division: c1 inlines into the aggregate scans while multiply-referenced agg CTE c2 is shared once
EXPLAIN (COSTS OFF) WITH c1 AS (SELECT k, v AS q FROM ta_f), c2 AS (SELECT k, sum(q) AS s, count(*) AS c FROM c1 GROUP BY k)
	SELECT a.k, a.c, b.c FROM c2 a JOIN c2 b ON a.k = b.k JOIN (SELECT k, sum(q) AS t FROM c1 GROUP BY k) x ON x.k = a.k;

-- 4. a range join with an equality key under a LEFT, RIGHT or anti join; bounds of a date at the largest finite date and 'infinity'; a LEFT JOIN of a join read with COALESCE
BEGIN;
SELECT 'LEFT @> + equi' AS q, * FROM ta_check($$SELECT p.label, count(*), sum(f.v) FROM ta_f f LEFT JOIN ta_p p ON p.r @> f.d AND f.k = p.k GROUP BY 1$$);
SELECT 'NOT EXISTS @> + equi' AS q, * FROM ta_check($$SELECT f.k, count(*) FROM ta_f f WHERE NOT EXISTS (SELECT FROM ta_p p WHERE p.r @> f.d AND p.k = f.k) GROUP BY 1$$);
SELECT 'RIGHT @> + equi' AS q, * FROM ta_check($$SELECT p.label, count(f.id) FROM ta_f f RIGHT JOIN ta_p p ON p.r @> f.d AND f.k = p.k GROUP BY 1$$);
SELECT 'date BETWEEN the largest date' AS q, * FROM ta_check($$SELECT p.label, count(*) FROM ta_f f JOIN (VALUES ('x', date '2024-01-10', date '5874897-12-31'),
	('y', date '5874897-12-31', 'infinity'::date), ('z', date '2024-02-01', 'infinity'::date)) p(label, lo, hi) ON f.d BETWEEN p.lo AND p.hi GROUP BY 1$$);
SELECT 'date > the largest date' AS q, * FROM ta_check($$SELECT p.label, count(*) FROM ta_f f JOIN (VALUES ('x', date '5874897-12-31', 'infinity'::date),
	('y', date '2024-01-10', date '5874897-12-31'), ('z', date '5874897-12-31', date '5874897-12-31')) p(label, lo, hi) ON f.d > p.lo AND f.d <= p.hi GROUP BY 1$$);
COMMIT;
-- fact rows at the largest finite date and at 'infinity', against bounds there and periods that exclude both bounds
BEGIN;
INSERT INTO ta_f VALUES (20001, 1, '5874897-12-31', 1, 0, 1), (20002, 2, 'infinity', 2, 1, 2), (20003, 3, '-infinity', 3, 2, 3);
SELECT 'date BETWEEN, fact rows at the end' AS q, * FROM ta_check($$SELECT p.label, count(*), sum(f.v) FROM ta_f f JOIN (VALUES ('x', date '2024-01-10', date '5874897-12-31'),
	('y', date '5874897-12-31', 'infinity'::date), ('z', date '2024-02-01', 'infinity'::date)) p(label, lo, hi) ON f.d BETWEEN p.lo AND p.hi GROUP BY 1$$);
SELECT 'date >, fact rows at the end' AS q, * FROM ta_check($$SELECT p.label, count(*), sum(f.v) FROM ta_f f JOIN (VALUES ('x', date '5874897-12-31', 'infinity'::date),
	('y', date '2024-01-10', date '5874897-12-31'), ('z', '-infinity'::date, date '2024-01-03')) p(label, lo, hi) ON f.d > p.lo AND f.d <= p.hi GROUP BY 1$$);
SELECT '() date bounds, fact rows at the end' AS q, * FROM ta_check($$SELECT p.label, count(*), sum(f.v) FROM ta_f f JOIN (VALUES
	('x', daterange('2024-01-10', '5874897-12-31', '()')), ('y', daterange('5874897-12-30', 'infinity', '()')), ('z', daterange('-infinity', '2024-01-03', '()'))) p(label, r) ON f.d <@ p.r GROUP BY 1$$);
ROLLBACK;
BEGIN;
SELECT 'COALESCE of a LEFT JOIN of a join' AS q, * FROM ta_check($$SELECT coalesce(d2.region, 'none') AS region, count(d2.id) AS cd, count(*) AS c FROM ta_f f
	LEFT JOIN (ta_d1 d1 JOIN ta_d2 d2 ON d1.d2_id = d2.id AND d2.region <> 'r0') ON f.d1_id = d1.id GROUP BY 1$$);
COMMIT;
-- the periods of a LEFT range join that grew past work_mem after ANALYZE: no chunk of them answers the join
CREATE TABLE ta_pb (label text, k int, r daterange) WITH (autovacuum_enabled = false);
INSERT INTO ta_pb SELECT 'l' || g % 50, g % 3, daterange(date '2024-01-01' + g % 60, date '2024-01-01' + g % 60 + 3) FROM generate_series(1, 20) g;
ANALYZE ta_pb;
INSERT INTO ta_pb SELECT 'l' || g % 50, g % 3, daterange(date '2024-01-01' + g % 60, date '2024-01-01' + g % 60 + 3) FROM generate_series(21, 1000) g;
BEGIN;
SET LOCAL work_mem = '64kB';
SELECT f.k, count(*) AS c, count(p.label) AS cl, sum(f.v) FROM ta_f f LEFT JOIN ta_pb p ON f.d <@ p.r WHERE f.id <= 2000 GROUP BY 1 ORDER BY 1;
ROLLBACK;
SET sift.enable_agg = off;
SELECT f.k, count(*) AS c, count(p.label) AS cl, sum(f.v) FROM ta_f f LEFT JOIN ta_pb p ON f.d <@ p.r WHERE f.id <= 2000 GROUP BY 1 ORDER BY 1;
RESET sift.enable_agg;

DROP FUNCTION ta_check(text), ta_plan(text);
DROP TABLE ta_f, ta_d1, ta_d2, ta_p, ta_pb;
RESET sift.agg_force;
