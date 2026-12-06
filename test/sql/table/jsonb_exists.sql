-- The key tests of a jsonb document beside a test of another column: ?, ?|, ?&, NOT ?, @> and ->> over every shape of document (an object with the key, its JSON null,
-- a value its declared path cannot hold, an array and a string that hold the key, a SQL NULL). The leaves of a table keep no presence of their key: ? is no test of the scan, the node
-- reads it from the document. Verified across all 4 format/AM flavors (F2/F1 x sift_col/sift_table).
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;

CREATE TABLE heap_docs AS
SELECT i AS id, i % 10 AS n,
       CASE i % 7 WHEN 0 THEN NULL WHEN 1 THEN '{"b": "x"}' WHEN 2 THEN '["a", "z"]' WHEN 3 THEN '"a"'
            WHEN 4 THEN '{"a": null}' WHEN 5 THEN '{"a": "str"}' ELSE jsonb_build_object('a', i, 'b', 'y') END::jsonb AS doc
FROM generate_series(1, 20000) i;

SELECT flavor, rel FROM sift_helpers.make_twins(
	'heap_docs', 'id, n, doc', '{"paths": "doc.a float8, doc.b astext"}', prefix => 'je'
) ORDER BY flavor;
VACUUM (FREEZE, ANALYZE) heap_docs;

CREATE TEMP TABLE queries (ord serial, q text, f2_plan text, f1_plan text);
INSERT INTO queries (q, f2_plan, f1_plan) VALUES
	('SELECT count(*) FROM @T WHERE doc ? ''a'' AND n < 5', 'pushed', 'pushed'),
	('SELECT n, count(*) FROM @T WHERE doc ? ''a'' AND id BETWEEN 100 AND 15000 GROUP BY n', 'pushed', 'pushed'),
	('SELECT count(*) FROM @T WHERE doc ?| ''{a,q}'' AND n < 5', 'pushed', 'pushed'),
	('SELECT count(*) FROM @T WHERE doc ?& ''{a,b}'' AND n < 5', 'pushed', 'pushed'),
	('SELECT count(*) FROM @T WHERE NOT (doc ? ''a'') AND n < 5', 'pushed', 'pushed'),
	('SELECT count(*) FROM @T WHERE doc @> ''{"b": "y"}'' AND n < 5', 'pushed', 'pushed'),
	('SELECT count(*) FROM @T WHERE doc->>''b'' = ''y'' AND n < 5', 'pushed', 'pushed'),
	('SELECT count(*), sum((doc->>''a'')::float8) FROM @T WHERE jsonb_typeof(doc->''a'') = ''number'' AND n < 5', 'pushed', 'normal');

SELECT ord,
       sift_helpers.assert_parity('all 4 flavors', q, ARRAY['heap_docs', 'f2_col', 'f1_col', 'f2_tbl', 'f1_tbl']),
       sift_helpers.assert_parity('f2 tbl plan', q, ARRAY['f2_tbl'], f2_plan),
       sift_helpers.assert_parity('f1 tbl plan', q, ARRAY['f1_tbl'], f1_plan)
FROM queries ORDER BY ord;

DROP TABLE je_f2_col, je_f1_col, je_f2_tbl, je_f1_tbl, heap_docs;
DROP EXTENSION pg_sift_helpers;
