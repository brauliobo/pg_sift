-- The vectorized expressions of a qual (agg/vexpr): a numeric NaN moves through COALESCE and CASE with its row, whether or not another row of the batch is NULL, and compares as
-- PostgreSQL compares it; a function of PostgreSQL that raises at once for a later row (LIKE with a pattern that ends with its escape) does not come before the error an earlier
-- row raised first (a division by zero), whichever operation runs first, as PostgreSQL evaluates rows in order; a row past the one that failed is NULL to the comparisons and IN
-- lists after it and is no NaN to refuse. Each check prints t.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
-- sift._test_vexpr reads w as numeric(30, 3) of unscaled integers: 13000 is 13.000
CREATE FUNCTION vexpr(prog text, m bool[], w numeric[]) RETURNS text LANGUAGE sql AS $$
	SELECT string_agg(coalesce(e.res, 'null'), ',' ORDER BY e.ord)
	FROM sift._test_vexpr(prog, array_fill(0::int8, ARRAY[cardinality(w)]), array_fill(0::int8, ARRAY[cardinality(w)]), array_fill(0, ARRAY[cardinality(w)]),
						  array_fill(0::float8, ARRAY[cardinality(w)]), array_fill(0::float8, ARRAY[cardinality(w)]), m, array_fill('{}'::jsonb, ARRAY[cardinality(w)]),
						  NULL, NULL, w) AS e $$;
CREATE FUNCTION heap(expr text, m bool[], w numeric[]) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE format('SELECT string_agg(coalesce((%s)::text, ''null''), '','' ORDER BY o) FROM unnest($1, $2) WITH ORDINALITY AS u(m, w, o)', expr) USING m, w INTO r;
	RETURN r;
END $$;
SELECT vexpr('(gt (coalesce w 0N3) 12500N3)', '{t,t,t,t}', '{NaN,NULL,13000,1000}') = heap('COALESCE(w / 1000, 0) > 12.5', '{t,t,t,t}', '{NaN,NULL,13000,1000}') AS coalesce_nan_beside_null;
SELECT vexpr('(gt (coalesce w 0N3) 12500N3)', '{t,t}', '{NaN,13000}') = heap('COALESCE(w / 1000, 0) > 12.5', '{t,t}', '{NaN,13000}') AS coalesce_nan_no_null;
SELECT vexpr('(gt (case (when m w) (else 0N3)) 12500N3)', '{t,f,t,f}', '{NaN,NaN,13000,13000}') =
	heap('CASE WHEN m THEN w / 1000 ELSE 0 END > 12.5', '{t,f,t,f}', '{NaN,NaN,13000,13000}') AS case_nan;
SELECT vexpr('(eq (case (when m 0N3) (else w)) 0N3)', '{t,f,f,t}', '{1000,NaN,NULL,NaN}') =
	heap('(CASE WHEN m THEN 0 ELSE w END) = 0', '{t,f,f,t}', '{1000,NaN,NULL,NaN}') AS case_else_nan;

-- the error of the first row: the qual is pushed into the scan of a Format 1 index, which runs it as vectorized expressions
SET sift.test_create_format1 = on;
CREATE TABLE eh (id int, i int, j int, s text, n1 numeric, n2 numeric, n3 numeric(10, 2));
INSERT INTO eh SELECT g, g, CASE WHEN g = 1 THEN 0 ELSE 1 END, 'v' || g, g, 1, CASE WHEN g = 2 THEN 'NaN'::numeric ELSE g END FROM generate_series(1, 100) g;
CREATE TABLE ec (LIKE eh);
INSERT INTO ec SELECT * FROM eh;
CREATE INDEX ec_col ON ec USING sift_col (id, i, j, s, n1, n2, n3);
ANALYZE eh, ec;
SET sift.agg_force = on;
CREATE FUNCTION error_of(q text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE q;
	RETURN 'none';
EXCEPTION WHEN OTHERS THEN RETURN SQLERRM;
END $$;
CREATE FUNCTION pushed(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE line text; n int := 0;
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (COSTS off) ' || q LOOP n := n + (line ~ 'Pushed Filter')::int; END LOOP;
	RETURN n = 1;
END $$;
SELECT pushed(q) AS pushed, error_of(q) AS sift, error_of(replace(q, ' ec ', ' eh ')) AS heap
FROM (VALUES ($q$SELECT count(*) FROM ec WHERE (CASE WHEN i / j > 0 THEN s ELSE 'x' END) LIKE 'v2\'$q$),
	($q$SELECT count(*) FROM ec WHERE i / j > 0 AND (n1 + n2) = 5$q$),
	($q$SELECT count(*) FROM ec WHERE (CASE WHEN i / j > 0 THEN lower(s) ELSE 'x' END) = 'v2'$q$),
	($q$SELECT count(*) FROM ec WHERE (CASE WHEN i / j > 0 THEN lower(s) ELSE 'x' END) IN ('v2', 'v3')$q$),
	($q$SELECT count(*) FROM ec WHERE (CASE WHEN id > 1 THEN s ELSE 'x' END) LIKE 'v2\' OR i / j > 0$q$),
	($q$SELECT count(*) FROM ec WHERE i / j > 0 AND n3 * 2 > 0$q$)) AS v(q);
DROP TABLE ec, eh;
DROP FUNCTION vexpr(text, bool[], numeric[]), heap(text, bool[], numeric[]), error_of(text), pushed(text);
DROP EXTENSION pg_sift_test;
