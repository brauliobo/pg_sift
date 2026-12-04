-- A numeric NaN is one more distinct value of COUNT(DISTINCT) (agg/group/nan.h), never NULL. The distinct values of pre-aggregated cells (agg/group/cells.c), fed straight to the groups by
-- sift._test_dist_cells: a NaN after three inline values of a group (Tier 0), after a pool of many (Tier 1/2), and for two COUNT(DISTINCT) of the same argument (one fused table), for a
-- set of keys and a set of none, in batches small enough that the NaN meets values counted before it. Then over the stored values of Format 1 and 2 indexes: GROUP BY a numeric with NaN
-- rows and COUNT(DISTINCT (numeric, int)), whose NaN is a value of the key. Each check prints t.
SET client_min_messages = warning;
CREATE FUNCTION sift._test_dist_cells(vals int8[], keys int4[], batch int4, fused bool) RETURNS TABLE (k int4, n int8, n2 int8)
	AS '$libdir/pg_sift', 'sift_test_dist_cells' LANGUAGE C;
-- the counts of the heap: a NULL element of vals is a NaN
CREATE FUNCTION want(vals int8[], keys int4[], fused bool) RETURNS TABLE (k int4, n int8, n2 int8) LANGUAGE sql AS $$
	SELECT k, count(DISTINCT coalesce(v::numeric, 'NaN')), CASE WHEN fused THEN count(DISTINCT coalesce(v::numeric, 'NaN')) END
	FROM unnest(vals, coalesce(keys, array_fill(NULL::int4, ARRAY[cardinality(vals)]))) AS u(v, k) GROUP BY k $$;
CREATE FUNCTION same(vals int8[], keys int4[], batch int4, fused bool) RETURNS boolean LANGUAGE sql AS $$
	SELECT count(*) = 0 FROM ((SELECT * FROM sift._test_dist_cells(vals, keys, batch, fused) EXCEPT ALL SELECT * FROM want(vals, keys, fused))
		UNION ALL (SELECT * FROM want(vals, keys, fused) EXCEPT ALL SELECT * FROM sift._test_dist_cells(vals, keys, batch, fused))) d $$;

SELECT c.name, f.fused, same(c.vals, c.keys, c.batch, f.fused) AS same
FROM (VALUES
	('tier 0: a NaN after three inline values, then the value after them', '{1,2,3,NULL,4}'::int8[], '{1,1,1,1,1}'::int4[], 3),
	('tier 0: a NaN before the values', '{NULL,1,2,3,4}', '{1,1,1,1,1}', 1),
	('tier 1/2: a NaN after a pool of values', (SELECT array_agg(g) || '{NULL,1,2,600}'::int8[] FROM generate_series(1, 500) g),
		array_fill(7, ARRAY[504]), 250),
	('two groups, NaNs in each', '{1,NULL,2,NULL,3,4,NULL,5,6,7}', '{1,1,2,2,1,1,2,2,1,2}', 4),
	('no keys', '{1,2,NULL,3,NULL,4}', NULL, 2)) AS c(name, vals, keys, batch),
	(VALUES (false), (true)) AS f(fused)
ORDER BY 1, 2;

CREATE TABLE nh (id int, x int, n numeric(10, 2));
INSERT INTO nh SELECT g, g % 3, CASE WHEN g % 7 = 0 THEN 'NaN'::numeric WHEN g % 11 = 0 THEN NULL ELSE (g % 5) / 4.0 END FROM generate_series(1, 2000) g;
SET sift.test_create_format1 = on;
CREATE TABLE n1 AS TABLE nh;
CREATE INDEX n1_col ON n1 USING sift_col (id, x, n);
SET sift.test_create_format1 = off;
CREATE TABLE n2 AS TABLE nh;
CREATE INDEX n2_col ON n2 USING sift_col (id, x, n);
VACUUM (FREEZE, ANALYZE) nh, n1, n2;
SET sift.agg_force = on;
CREATE FUNCTION rows_of(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE format('SELECT string_agg(t::text, '';'' ORDER BY t::text) FROM (%s) t', q) INTO r;
	RETURN r;
EXCEPTION WHEN OTHERS THEN RETURN SQLERRM;
END $$;
CREATE FUNCTION pushed(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE line text; n int := 0;
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (COSTS off) ' || q LOOP n := n + (line ~ 'Sift Aggregate')::int; END LOOP;
	RETURN n > 0;
END $$;
SELECT t.t AS format, w.workers, q.q, pushed(replace(q.q, '@', t.t)) AS pushed, rows_of(replace(q.q, '@', t.t)) = rows_of(replace(q.q, '@', 'nh')) AS same
FROM (VALUES ('n1'), ('n2')) AS t(t), (VALUES (0), (2)) AS w(workers),
	(VALUES ('SELECT n, count(*), count(n), sum(n) FROM @ GROUP BY n'),
		('SELECT x, count(DISTINCT n), count(DISTINCT (n, x)) FROM @ GROUP BY x'),
		('SELECT count(DISTINCT n), count(DISTINCT (n, x)), count(DISTINCT (x, n)) FROM @')) AS q(q),
	LATERAL set_config('max_parallel_workers_per_gather', w.workers::text, false)
ORDER BY 1, 2, 3;
DROP TABLE nh, n1, n2;
DROP FUNCTION sift._test_dist_cells(int8[], int4[], int4, bool), want(int8[], int4[], bool), same(int8[], int4[], int4, bool), rows_of(text), pushed(text);
