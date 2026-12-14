-- Algebraic rollups: grouping sets summed from the finest one under FILTER (WHERE ..) (src/agg/group/sets.c), the average and the key-disjoint count(DISTINCT) of the arms of a UNION ALL
-- (src/agg/plan/union_partial.c), and the cubes of SEC_PREAGG answering grouping sets, date_trunc keys and FILTER clauses on their dimensions (src/agg/cube.c, src/col/f2/agg/preagg_filter.c).
-- Each statement runs with the scan and without it (sift.enable_agg off) and the rows are compared as text, so a numeric of another scale differs; the other columns say what answered it:
-- summed the sets derived from finer groups, preagg the granules the cubes answered, pushed a Sift Aggregate under the UNION ALL.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET timezone = 'America/Sao_Paulo';
CREATE TABLE q1 (id int PRIMARY KEY, region text, tier int, flag bool, ts timestamp, qty int, price numeric(10,2)) WITH (autovacuum_enabled = false);
INSERT INTO q1 SELECT i, CASE WHEN i % 17 = 0 THEN NULL ELSE 'r' || i % 4 END, CASE WHEN i % 13 = 0 THEN NULL ELSE i % 3 END, i % 2 = 0,
	timestamp '2025-01-01' + (i % 6) * interval '7 hours', CASE WHEN i % 23 = 0 THEN NULL ELSE i % 97 END,
	CASE WHEN i % 29 = 0 THEN NULL ELSE (i % 501) / 4.0 END
FROM generate_series(1, 16000) i;
CREATE INDEX q1_col ON q1 USING sift_col (id, region, tier, flag, ts, qty, price) WITH (key_order = 'id', preagg = 'cube(region, tier, flag, ts)');
VACUUM q1; ANALYZE q1;
SET sift.agg_force = on;

CREATE FUNCTION q1_rows(q text, scan bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.enable_agg', CASE WHEN scan THEN 'on' ELSE 'off' END, true);
	EXECUTE format('SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (%s) t', q) INTO r;
	RETURN r;
END $$;

CREATE FUNCTION q1_plan(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; p text := '';
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP p := p || l || E'\n'; END LOOP;
	RETURN p;
END $$;

CREATE FUNCTION q1_pushed(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text; pushed bool := false;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP pushed := pushed OR l ~ 'Custom Scan \(Sift (Aggregate|Two-Level Aggregate)\)'; END LOOP;
	RETURN pushed;
END $$;

CREATE TABLE q1_cases (n int, q text);
-- 1-5 FILTER under grouping sets: empty filtered groups (count 0, NULL sum, min, max and avg), NULL keys, GROUPING(); a clause on a measure (qty) is scanned, one on dimensions answered by the cubes
INSERT INTO q1_cases VALUES
 (1, $q$SELECT region, tier, count(*) FILTER (WHERE flag) AS c, sum(qty) FILTER (WHERE qty > 50) AS s, min(qty) FILTER (WHERE qty > 90) AS lo, max(qty) FILTER (WHERE qty > 1000) AS none,
	avg(qty) FILTER (WHERE qty < 10) AS a, grouping(region, tier) AS g FROM q1 GROUP BY GROUPING SETS ((region, tier), (region), ())$q$),
 (2, $q$SELECT region, flag, count(qty) FILTER (WHERE qty % 2 = 0) AS c, sum(price) FILTER (WHERE qty > 40) AS s, max(price) FILTER (WHERE qty < 0) AS none FROM q1 GROUP BY CUBE (region, flag)$q$),
 (3, $q$SELECT region, tier, count(*) FILTER (WHERE tier = 1) AS c1, sum(qty) FILTER (WHERE region = 'r1') AS s1, min(qty) FILTER (WHERE flag) AS lo, max(qty) FILTER (WHERE tier IS NULL) AS hi,
	avg(qty) FILTER (WHERE region IN ('r0', 'r2')) AS a, count(*) FILTER (WHERE region = 'nowhere') AS none, grouping(region, tier) AS g FROM q1 GROUP BY ROLLUP (region, tier)$q$),
 (4, $q$SELECT region, tier, count(*), sum(qty), min(price), max(price), grouping(region) AS g FROM q1 GROUP BY GROUPING SETS ((region, tier), (tier), ())$q$),
 (5, $q$SELECT region, count(*) FILTER (WHERE id < 0) AS c, sum(qty) FILTER (WHERE id < 0) AS s FROM q1 GROUP BY ROLLUP (region)$q$),
-- 6-9 binned keys from the cells: date_trunc and date_bin of a timestamp, with grouping sets and a FILTER; date_trunc of a timestamptz depends on the time zone and is scanned
 (6, $q$SELECT date_trunc('day', ts) AS d, count(*), min(qty), sum(qty) FROM q1 GROUP BY 1$q$),
 (7, $q$SELECT date_trunc('hour', ts) AS h, region, count(*) FILTER (WHERE flag) AS c, max(qty) FROM q1 GROUP BY ROLLUP (1, 2)$q$),
 (8, $q$SELECT date_bin('12 hours', ts, timestamp '2024-12-31 06:00') AS b, tier, sum(qty), count(*) FROM q1 GROUP BY GROUPING SETS ((1, 2), (1))$q$),
 (9, $q$SELECT date_trunc('day', ts::timestamptz) AS d, count(*), sum(qty) FROM q1 GROUP BY 1$q$),
-- 10 distinct counts of the cells under FILTER into every set
 (10, $q$SELECT region, count(DISTINCT tier) FILTER (WHERE flag) AS d, count(DISTINCT region) FILTER (WHERE tier = 2) AS r FROM q1 GROUP BY ROLLUP (region)$q$);
SELECT n, scan = normal AS same_rows, length(normal) > 0 AS has_rows, coalesce(substring(plan from 'Grouping Sets Derived From Finer Groups: (\d+)')::int, 0) AS summed,
	plan ~ '[1-9]\d* answered from stored aggregates' AS preagg
FROM q1_cases, LATERAL (SELECT q1_rows(q, true) AS scan, q1_rows(q, false) AS normal, q1_plan(q) AS plan) r ORDER BY n;

-- live rows: an insert is scanned and a delete is subtracted from the cells of its granule
INSERT INTO q1 SELECT i, 'r' || i % 5, i % 4, i % 3 = 0, timestamp '2025-01-03' + (i % 3) * interval '5 hours', i % 89, (i % 77) / 4.0
FROM generate_series(16001, 16400) i;
DELETE FROM q1 WHERE id % 1000 = 7 OR id BETWEEN 16391 AND 16400;
SELECT n, scan = normal AS same_rows, plan ~ '[1-9]\d* answered from stored aggregates' AS preagg, plan ~ '[1-9]\d* corrected for dead rows' AS corrected
FROM q1_cases, LATERAL (SELECT q1_rows(q, true) AS scan, q1_rows(q, false) AS normal, q1_plan(q) AS plan) r WHERE n IN (3, 4, 6, 7, 8, 10) ORDER BY n;

-- 11-20 the arms of a UNION ALL: the average of integers and numerics as the sums of their sums and counts (the scale of the numeric quotient included), FILTER, HAVING, NULLs and an empty arm;
-- count(DISTINCT) summed when a key is a different constant in each arm, and pushed by adding the single distinct column to each arm's GROUP BY when arms share or lack a constant key
CREATE TABLE q1_union (n int, q text);
INSERT INTO q1_union VALUES
 (11, $q$SELECT region, avg(qty) AS a, count(*) AS c FROM (SELECT region, qty FROM q1 WHERE tier = 0 UNION ALL SELECT region, qty FROM q1 WHERE tier = 2) u GROUP BY 1$q$),
 (12, $q$SELECT tier, avg(price) AS a, avg(price) FILTER (WHERE flag) AS f, sum(price) AS s FROM (SELECT tier, price, flag FROM q1 WHERE qty < 30 UNION ALL SELECT tier, price, flag FROM q1 WHERE qty > 70) u GROUP BY 1$q$),
 (13, $q$SELECT avg(qty) AS a, avg(price) AS p FROM (SELECT qty, price FROM q1 WHERE id < 0 UNION ALL SELECT qty, price FROM q1 WHERE qty IS NULL) u$q$),
 (14, $q$SELECT region, avg(price) AS a FROM (SELECT region, price FROM q1 WHERE id < 0 UNION ALL SELECT region, price FROM q1 WHERE tier = 1) u GROUP BY 1 HAVING avg(price) > 60$q$),
 (15, $q$SELECT region, avg(qty::int8) AS a, avg(qty::int2) AS b FROM (SELECT region, qty FROM q1 WHERE flag UNION ALL SELECT region, qty FROM q1 WHERE tier IS NULL) u GROUP BY 1$q$),
 (16, $q$SELECT src, region, count(DISTINCT qty) AS d, count(*) AS c FROM (SELECT 'a' AS src, region, qty FROM q1 WHERE tier = 0 UNION ALL SELECT 'b', region, qty FROM q1 WHERE tier = 1) u GROUP BY 1, 2$q$),
 (17, $q$SELECT src, count(DISTINCT region) AS d FROM (SELECT 1 AS src, region FROM q1 WHERE flag UNION ALL SELECT 2, region FROM q1 WHERE qty < 5 UNION ALL SELECT 3, region FROM q1 WHERE id < 0) u GROUP BY 1$q$),
 (18, $q$SELECT src, region, count(DISTINCT qty) AS d FROM (SELECT 'a' AS src, region, qty FROM q1 WHERE tier = 0 UNION ALL SELECT 'a', region, qty FROM q1 WHERE tier = 1) u GROUP BY 1, 2$q$),
 (19, $q$SELECT region, count(DISTINCT qty) AS d FROM (SELECT region, qty FROM q1 WHERE tier = 0 UNION ALL SELECT region, qty FROM q1 WHERE tier = 1) u GROUP BY 1$q$),
 (20, $q$SELECT region, avg(qty::float8) AS a FROM (SELECT region, qty FROM q1 WHERE tier = 0 UNION ALL SELECT region, qty FROM q1 WHERE tier = 2) u GROUP BY 1$q$);
SELECT n, scan = normal AS same_rows, length(normal) > 0 AS has_rows, q1_pushed(q) AS pushed
FROM q1_union, LATERAL (SELECT q1_rows(q, true) AS scan, q1_rows(q, false) AS normal) r ORDER BY n;

-- the arms of an average compute its sum and its count
SET sift.enable_agg = on;
EXPLAIN (COSTS OFF) SELECT region, avg(price) FROM (SELECT region, price FROM q1 WHERE tier = 0 UNION ALL SELECT region, price FROM q1 WHERE tier = 2) u GROUP BY 1;
RESET sift.enable_agg;
RESET sift.agg_force;
DROP FUNCTION q1_rows, q1_plan, q1_pushed;
DROP TABLE q1_cases, q1_union, q1;
