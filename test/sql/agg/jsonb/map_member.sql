-- `(doc -> 'metrics' ->> 'm_a')::float8` of a path the paths option of an index of format major 2 declares below a top-level key (`doc.metrics.m_a float8`): the leaf holds one value a row, so
-- Sift Aggregate reads it as it reads a top-level key, a value the leaf cannot hold from the exception of its row. A member of a map (`doc.mm.* float8`) is one element of its group, which the scan
-- finds by its key in each row on Format 2, and Format 1 reads from its map. Each statement runs with the scan and without it: `scan` or `plain`, then whether the rows (or the error) are the
-- same; `why` says whether sift.explain_why reports an arm the plan uses.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SET sift.test_create_format1 = off;
-- the member of a row of group 5 is the text `bad` when bad: the others hold a number, a number as a string, null, no member, or a metrics that is no object
CREATE FUNCTION mm_make(tbl text, bad bool, f1 bool) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	PERFORM set_config('sift.test_create_format1', f1::text, true);
	EXECUTE format('CREATE TABLE %I (id int, kind text, doc jsonb) WITH (autovacuum_enabled = false)', tbl);
	EXECUTE format($i$INSERT INTO %I SELECT i, 'k' || i %% 4, CASE WHEN i %% 31 = 0 THEN NULL ELSE jsonb_build_object(
		'metrics', CASE i %% 9 WHEN 1 THEN '[1, 2]'::jsonb WHEN 2 THEN '"m_a"'::jsonb WHEN 3 THEN '{}'::jsonb
			ELSE jsonb_build_object('m_a', CASE i %% 9 WHEN 4 THEN 'null'::jsonb WHEN 5 THEN CASE WHEN %L THEN '"bad"'::jsonb ELSE to_jsonb('7.5'::text) END
				WHEN 6 THEN to_jsonb((i %% 5)::text) ELSE to_jsonb((i %% 13) * 0.25) END, 'm_b', i %% 7) END,
		'mm', jsonb_build_object('x', (i %% 11) * 0.5, 'y', i %% 3)) END FROM generate_series(1, 1200) i$i$, tbl, bad);
	EXECUTE format('CREATE INDEX %I ON %I USING sift_col (id, kind, doc) WITH (paths = ''doc.metrics.m_a float8, doc.metrics.m_b float8, doc.mm.* float8'')', tbl || '_col', tbl);
END $$;
SELECT mm_make('mm', false, false), mm_make('mm_bad', true, false), mm_make('mm_f1', false, true);
VACUUM ANALYZE mm, mm_bad, mm_f1;
SELECT sift._test_index_format('mm_col') AS f2, sift._test_index_format('mm_f1_col') AS f1;

CREATE FUNCTION mm_check(q text) RETURNS text LANGUAGE sql AS $$
	SELECT sift_helpers.agg_check_outcome(q) || CASE WHEN EXISTS (SELECT 1 FROM sift.explain_why(q) WHERE used) THEN ' why' ELSE '' END
$$;
CREATE TABLE shapes (n int, label text, q text);
INSERT INTO shapes VALUES
  (1, 'sum and avg',        $q$SELECT kind, sum((doc -> 'metrics' ->> 'm_a')::float8) AS total, avg((doc -> 'metrics' ->> 'm_a')::float8) AS mean FROM @ GROUP BY 1$q$),
  (2, 'rounded',            $q$SELECT kind, round(avg((doc -> 'metrics' ->> 'm_a')::float8)::numeric, 3) AS mean, count(*) AS n FROM @ WHERE id > 100 GROUP BY 1$q$),
  (3, 'two members',        $q$SELECT max((doc -> 'metrics' ->> 'm_a')::float8), min((doc -> 'metrics' ->> 'm_b')::float8), count((doc -> 'metrics' ->> 'm_b')::float8) FROM @$q$),
  (4, 'member as key',      $q$SELECT (doc -> 'metrics' ->> 'm_b')::float8 AS b, count(*) FROM @ GROUP BY 1$q$),
  (5, 'undeclared member',  $q$SELECT sum((doc -> 'metrics' ->> 'm_z')::float8) FROM @$q$),
  (6, 'member of a map',    $q$SELECT kind, sum((doc -> 'mm' ->> 'x')::float8) AS x FROM @ GROUP BY 1$q$);

SELECT tbl, n, label, mm_check(replace(q, '@', tbl)) AS outcome
FROM (VALUES (1, 'mm'), (2, 'mm_bad'), (3, 'mm_f1')) t(ord, tbl), shapes ORDER BY ord, n;

-- after writes and after the vacuum that rewrites the segments
INSERT INTO mm SELECT 3000 + i, 'k' || i % 4, jsonb_build_object('metrics', jsonb_build_object('m_a', i * 0.5, 'm_b', 'n' || i)) FROM generate_series(1, 200) i;
UPDATE mm SET doc = doc - 'metrics' WHERE id % 13 = 0;
SELECT 'after writes' AS stage, n, mm_check(replace(q, '@', 'mm')) AS outcome FROM shapes WHERE n <= 4 ORDER BY n;
VACUUM mm;
SELECT 'after vacuum' AS stage, n, mm_check(replace(q, '@', 'mm')) AS outcome FROM shapes WHERE n <= 4 ORDER BY n;

\pset format unaligned
\pset null '<NULL>'
CREATE TABLE items (id int, tag text, doc jsonb);
INSERT INTO items
SELECT i, v.tag, jsonb_build_object('metrics', v.metrics, 'items', '[{"n":1}]'::jsonb)
FROM generate_series(1, 3000) i
JOIN (VALUES (0, 'number', '{"score":5}'::jsonb), (1, 'json null', '{"score":null}'::jsonb), (2, 'missing', '{}'::jsonb))
	AS v(k, tag, metrics) ON v.k = i % 3;
INSERT INTO items VALUES
	(3001, 'exact', '{"metrics":{"score":9007199254740992},"items":[{"n":1}]}'),
	(3002, 'rounded', '{"metrics":{"score":9007199254740993},"items":[{"n":1}]}');
CREATE INDEX items_idx ON items USING sift_col (id, tag, doc)
	WITH (paths = 'doc.metrics.* float8, doc.items[]{n int4}', preagg = 'off');
VACUUM (FREEZE, ANALYZE) items;
\set unnest_eq 'SELECT tag, doc -> ''metrics'' -> ''score'' = %L::jsonb AS eq, count(e.n) FROM items CROSS JOIN LATERAL jsonb_to_recordset(doc -> ''items'') e(n int) GROUP BY 1, 2 ORDER BY 1, 2'
SELECT format(:'unnest_eq', 5) AS eq_small, format(:'unnest_eq', 9007199254740992) AS eq_large \gset
SELECT v.score, sift_helpers.plan_pushed(p.plan) AS pushed,
       sift_helpers.plan_last(p.plan, 'Rows Reread From Heap: (\d+)') AS heap_rereads
FROM (VALUES (5, :'eq_small'), (9007199254740992, :'eq_large')) v(score, q)
CROSS JOIN LATERAL (SELECT sift_helpers.plan_text(v.q, true) AS plan) p
ORDER BY v.score;
:eq_small;
:eq_large;
SET sift.test_agg_par_min_rows = 0;
SET max_parallel_workers_per_gather = 1;
SET parallel_leader_participation = off;
SELECT plan LIKE '%Parallel Custom Scan (Sift Aggregate)%' AND plan LIKE '%Workers Launched: 1%' AS worker,
       sift_helpers.plan_last(plan, 'Rows Reread From Heap: (\d+)') AS heap_rereads
FROM (SELECT sift_helpers.plan_text(:'eq_large', true) AS plan) p;
DROP TABLE items;

DROP TABLE shapes, mm, mm_bad, mm_f1;
DROP FUNCTION mm_check(text), mm_make(text, bool, bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
