-- The vectorized expressions of a qual (agg/vexpr): EXTRACT(EPOCH FROM timestamp) is a numeric of 128 bits, so the years past 294246 AD, whose epoch passes int64, compare and match
-- IN lists as PostgreSQL does (+-infinity among them); a numeric NaN moves through + - * and through the cast to float8 with its row (NaN with NULL is NULL). Each check prints t.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
-- sift._test_vexpr reads w as numeric(30, 3) of unscaled integers: 13000 is 13.000
CREATE FUNCTION vexpr(prog text, w numeric[]) RETURNS text LANGUAGE sql AS $$
	SELECT string_agg(coalesce(e.res, 'null'), ',' ORDER BY e.ord)
	FROM sift._test_vexpr(prog, array_fill(0::int8, ARRAY[cardinality(w)]), array_fill(0::int8, ARRAY[cardinality(w)]), array_fill(0, ARRAY[cardinality(w)]),
						  array_fill(0::float8, ARRAY[cardinality(w)]), array_fill(0::float8, ARRAY[cardinality(w)]), array_fill(true, ARRAY[cardinality(w)]),
						  array_fill('{}'::jsonb, ARRAY[cardinality(w)]), NULL, NULL, w) AS e $$;
CREATE FUNCTION heap(expr text, w numeric[]) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE format('SELECT string_agg(coalesce((%s)::text, ''null''), '','' ORDER BY o) FROM unnest($1) WITH ORDINALITY AS u(w, o)', expr) USING w INTO r;
	RETURN r;
END $$;
SELECT vexpr(p, w) = heap(h, w) AS same, vexpr(p, w) AS got
FROM (VALUES ('(gt (add w w) 0N3)', 'w / 1000 + w / 1000 > 0'),
	('(lt (sub w 1000N3) 0N3)', 'w / 1000 - 1 < 0'),
	('(gt (mul w 2N0) 3000N3)', '(w / 1000) * 2 > 3'),
	('(lt (neg w) 0N3)', '-(w / 1000) < 0'),
	('(isnull (add w w))', '(w / 1000 + w / 1000) IS NULL')) AS v(p, h),
	(VALUES ('{NaN,NULL,13000,-1000}'::numeric[]), ('{NaN,NaN,NULL,NULL}'), ('{1,2,3,NaN}')) AS r(w);

-- the qual is pushed into the scan of a Format 1 index, which runs it as vectorized expressions
SET sift.test_create_format1 = on;
CREATE TABLE eh (id int, ts timestamp, a numeric(12, 2));
INSERT INTO eh SELECT g, CASE WHEN g = 1 THEN '294270-01-01'::timestamp WHEN g = 2 THEN 'infinity' WHEN g = 3 THEN '-infinity' WHEN g = 4 THEN NULL
	ELSE '2020-01-01'::timestamp + g * interval '1 minute' END, CASE WHEN g % 5 = 0 THEN 'NaN' WHEN g % 7 = 0 THEN NULL ELSE g * 1.25 END FROM generate_series(1, 3000) g;
CREATE TABLE ec (LIKE eh);
INSERT INTO ec SELECT * FROM eh;
CREATE INDEX ec_col ON ec USING sift_col (id, ts, a);
ANALYZE eh, ec;
SET sift.agg_force = on;
RESET client_min_messages;
CREATE FUNCTION result_of(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE 'SELECT row(x.*)::text FROM (' || q || ') x' INTO r;
	RETURN r;
EXCEPTION WHEN OTHERS THEN RETURN SQLERRM;
END $$;
CREATE FUNCTION pushed(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE line text; n int := 0;
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (COSTS off) ' || q LOOP n := n + (line ~ 'Pushed Filter')::int; END LOOP;
	RETURN n = 1;
END $$;
SELECT pushed(q) AS pushed, result_of(q) = result_of(replace(q, ' ec ', ' eh ')) AS same, result_of(q) AS got
FROM (VALUES ($q$SELECT count(*), sum(id) FROM ec WHERE extract(epoch FROM ts) > 1.6e9$q$),
	($q$SELECT count(*), sum(id) FROM ec WHERE extract(epoch FROM ts) < 1.6e9$q$),
	($q$SELECT count(*), sum(id) FROM ec WHERE extract(epoch FROM ts) IN ('Infinity', '-Infinity', 1577836980)$q$),
	($q$SELECT count(*), sum(id) FROM ec WHERE extract(epoch FROM ts) = 9224097091200$q$),
	($q$SELECT count(*), sum(id) FROM ec WHERE a::float8 > 100$q$),
	($q$SELECT count(*), sum(id) FROM ec WHERE a + 1 > 100$q$)) AS v(q);
RESET ALL;
DROP TABLE ec, eh;
DROP FUNCTION vexpr(text, numeric[]), heap(text, numeric[]), result_of(text), pushed(text);
DROP EXTENSION pg_sift_test;
