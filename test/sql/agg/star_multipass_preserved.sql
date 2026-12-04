-- A star join read in passes over the parts of a dimension too big for work_mem, beside a RIGHT join dimension read once: the rows of the RIGHT dimension no fact row matched are
-- known only after the last pass, and come out once (sift.enable_agg = off gives the answer). The RIGHT or FULL dimension is the last of the lookup joins (agg/join/plan.c,
-- preserved_ok): a dimension that keeps the fact rows after it is a join of its own; a RIGHT dimension split in parts whose pass holds none of its rows, its rows of a NULL key and its
-- rows a RIGHT anti join keeps come out once too.
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE dim_a (id int PRIMARY KEY, label text);
INSERT INTO dim_a SELECT i, repeat('x', 40) || i FROM generate_series(1, 20000) i;
CREATE TABLE dim_b (id int PRIMARY KEY, kind text);
INSERT INTO dim_b SELECT i, 'k' || i % 5 FROM generate_series(1, 300) i;
-- rows of about 96 kB: dim_w is read in parts of its keys
CREATE TABLE dim_w (id int PRIMARY KEY, pad text);
INSERT INTO dim_w SELECT i, (SELECT string_agg(md5(i::text || g::text), '') FROM generate_series(1, 3000) g) FROM generate_series(1, 3) i;
INSERT INTO dim_w VALUES (500, 'unmatched');
CREATE TABLE dim_n (code int UNIQUE, kind text);
INSERT INTO dim_n SELECT CASE WHEN i <= 280 THEN i END, 'k' || i % 7 FROM generate_series(1, 300) i;
CREATE TABLE facts (id int, dim_a_id int, dim_b_id int);
-- the dim_b rows 101..200 are matched only by fact rows of the dim_a rows above 18000, which a later part of dim_a holds
INSERT INTO facts SELECT i, a, CASE WHEN a > 18000 THEN 101 ELSE 1 END + i % 100 FROM (SELECT i, 1 + (i * 7) % 20000 AS a FROM generate_series(1, 40000) i) s;
CREATE INDEX facts_col ON facts USING sift_col (id, dim_a_id, dim_b_id);
VACUUM (FREEZE, ANALYZE) facts, dim_a, dim_b, dim_w, dim_n;

CREATE FUNCTION answer(sql text, scan bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text; BEGIN
	PERFORM set_config('sift.enable_agg', scan::text, true);
	EXECUTE 'CREATE TEMP TABLE got ON COMMIT DROP AS ' || sql;
	SELECT string_agg(t::text, ';' ORDER BY t::text) INTO r FROM got t;
	DROP TABLE got;
	RETURN r;
END $$;
CREATE FUNCTION passes(sql text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE l text; BEGIN
	PERFORM set_config('sift.enable_agg', 'true', true);
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || sql LOOP
		IF l ~ 'Lookup Passes:' THEN RETURN substring(l FROM 'Lookup Passes: (\d+)')::int; END IF;
	END LOOP;
	RETURN 1;
END $$;
CREATE FUNCTION lookups(sql text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; BEGIN
	PERFORM set_config('sift.enable_agg', 'true', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || sql LOOP
		IF l ~ 'Lookup Joins:' THEN RETURN btrim(l); END IF;
	END LOOP;
	RETURN 'none';
END $$;

SET work_mem = '256kB';
SET sift.agg_force = on;
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT passes(q) > 1 AS passes, answer(q, true) = answer(q, false) AS same
FROM (SELECT 'SELECT b.id, count(f.id) AS matched, count(*) AS n, max(a.label) AS label FROM (facts f JOIN dim_a a ON f.dim_a_id = a.id) RIGHT JOIN dim_b b ON f.dim_b_id = b.id GROUP BY 1' AS q) x;
SELECT passes(q) > 1 AS passes, answer(q, true) = answer(q, false) AS same
FROM (SELECT 'SELECT b.kind, count(f.id) AS matched, count(*) AS n, max(a.label) AS label FROM (facts f JOIN dim_a a ON f.dim_a_id = a.id) FULL JOIN dim_b b ON f.dim_b_id = b.id GROUP BY 1' AS q) x;

SELECT passes(q) > 1 AS passes, answer(q, true) = answer(q, false) AS same, answer(q, true) AS got
FROM (VALUES
	('SELECT w.id, count(f.id) AS matched, count(*) AS n, max(length(w.pad)) AS w FROM facts f RIGHT JOIN dim_w w ON f.dim_b_id = w.id GROUP BY 1'),
	('SELECT w.id, count(f.id) AS matched, count(*) AS n, max(length(w.pad)) AS w FROM facts f FULL JOIN dim_w w ON f.dim_b_id = w.id GROUP BY 1')) v(q);
SELECT lookups(q), passes(q) > 1 AS passes, answer(q, true) = answer(q, false) AS same
FROM (VALUES
	('SELECT n.kind, count(f.id) AS matched, count(*) AS n, max(a.label) AS label FROM (facts f JOIN dim_a a ON f.dim_a_id = a.id) FULL JOIN dim_n n ON f.dim_b_id = n.code GROUP BY 1'),
	('SELECT b.kind, count(*) AS n FROM (facts f JOIN dim_a a ON f.dim_a_id = a.id) RIGHT JOIN dim_b b ON f.dim_b_id = b.id WHERE f.id IS NULL GROUP BY 1'),
	('SELECT b.kind, count(f.id) AS matched, count(*) AS n, count(a.label) AS label FROM (facts f RIGHT JOIN dim_b b ON f.dim_b_id = b.id) LEFT JOIN dim_a a ON f.dim_a_id = a.id GROUP BY 1'),
	('SELECT b.kind, count(f.id) AS matched, count(*) AS n, count(a.label) AS label FROM (facts f FULL JOIN dim_b b ON f.dim_b_id = b.id) LEFT JOIN dim_a a ON f.dim_a_id = a.id GROUP BY 1')) v(q)
ORDER BY q;

RESET work_mem;
RESET sift.agg_force;
RESET enable_seqscan;
RESET enable_indexscan;
RESET enable_bitmapscan;
DROP FUNCTION answer(text, bool), passes(text), lookups(text);
DROP TABLE facts, dim_a, dim_b, dim_w, dim_n;
