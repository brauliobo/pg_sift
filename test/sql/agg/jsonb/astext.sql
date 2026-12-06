-- The astext path type: a leaf that holds the text `->>` gives for any scalar (a string as it is, a number as numeric_out prints it, true and
-- false), so a regular expression or any text function on the text of a number runs on the column. Verified across F2 and F1 (sift_col and sift_table).
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000;
-- the rows are compared to the last bit: float sums add in the order of the rows, as the normal plan's do
SET sift.agg_exact_float = on;

CREATE TABLE a_src (id int, grp int, doc jsonb, metrics_a jsonb, items jsonb);
-- numbers with trailing zeros, exponents, negatives and 20 digits, strings that look like numbers, booleans, JSON nulls and absent keys
INSERT INTO a_src
SELECT i, i % 7,
       CASE i % 9 WHEN 0 THEN '{}' WHEN 1 THEN '{"label": 1.50}' WHEN 2 THEN '{"label": "1.50"}' WHEN 3 THEN '{"label": true}' WHEN 4 THEN '{"label": null}'
                  WHEN 5 THEN '{"label": 12}' WHEN 6 THEN '{"label": -0.0}' WHEN 7 THEN '{"label": 1e2}' ELSE '{"label": "x"}' END::jsonb,
       (SELECT coalesce(jsonb_object_agg('k' || k, (ARRAY['1.50', '7', '0.1', '-3', '100', '1e2', '12345678901234567890', '0.000001', '"12"', '"x"', 'true', 'null', '"7.5"'])[1 + (i * k + k * k) % 13]::jsonb), '{}')
        FROM generate_series(1, 1 + i % 6) k),
       CASE WHEN i % 11 = 0 THEN NULL
            ELSE (SELECT coalesce(jsonb_agg(jsonb_build_object('kind', 'c' || ((i + k) % 4),
                        'score', (ARRAY['1.50', '7', '0.125', '-3', '100', '1e2', '"12"', '"x"', 'true', 'null', '"7.5"', '2.25'])[1 + (i * k + k * k) % 12]::jsonb) ORDER BY k), '[]')
                  FROM generate_series(1, (i * 5) % 6) k) END
FROM generate_series(1, 3000) i;

SELECT flavor, rel FROM sift_helpers.make_twins(
	'a_src', 'id, grp, doc, metrics_a, items',
	'{"paths": "doc->label astext, metrics_a.* astext, items[]{kind text, score astext}"}',
	prefix => 'a_t'
) ORDER BY flavor;

CREATE TEMP TABLE a_q (ord serial, q text, plan_expect text);
INSERT INTO a_q (q, plan_expect) VALUES
	-- jsonb_each_text: the text of the value
	('SELECT s.key, count(*), count(s.value) FROM @T d CROSS JOIN LATERAL jsonb_each_text(d.metrics_a) s GROUP BY 1', 'pushed'),
	('SELECT s.value, count(*) FROM @T d CROSS JOIN LATERAL jsonb_each_text(d.metrics_a) s GROUP BY 1', 'pushed'),
	('SELECT s.key, avg(s.value::float8), count(*) FROM @T d CROSS JOIN LATERAL jsonb_each_text(d.metrics_a) s WHERE s.value ~ ''^[0-9.]+$'' GROUP BY 1', 'pushed'),
	('SELECT s.key, count(*) FROM @T d CROSS JOIN LATERAL jsonb_each_text(d.metrics_a) s WHERE s.value ~ ''^-?[0-9]+$'' OR s.value IN (''true'', ''x'') GROUP BY 1', 'pushed'),
	('SELECT length(s.value) AS len, count(*) FROM @T d CROSS JOIN LATERAL jsonb_each_text(d.metrics_a) s GROUP BY 1', 'pushed'),
	('SELECT d.grp, count(DISTINCT s.value) FROM @T d CROSS JOIN LATERAL jsonb_each_text(d.metrics_a) s GROUP BY 1', 'pushed'),
	-- jsonb_array_elements and ->>
	('SELECT e.v->>''kind'' AS kind, sum((e.v->>''score'')::float8), count(*) FROM @T d CROSS JOIN LATERAL jsonb_array_elements(d.items) e(v) WHERE e.v->>''score'' ~ ''^[0-9.]+$'' GROUP BY 1', 'pushed'),
	('SELECT e.v->>''score'' AS score, count(*) FROM @T d CROSS JOIN LATERAL jsonb_array_elements(d.items) e(v) GROUP BY 1', 'pushed'),
	('SELECT count(DISTINCT e.v->>''score'') FROM @T d CROSS JOIN LATERAL jsonb_array_elements(d.items) e(v)', 'pushed'),
	('SELECT e.score, count(*) FROM @T d CROSS JOIN LATERAL jsonb_to_recordset(d.items) e(kind text, score text) GROUP BY 1', 'pushed'),
	('SELECT count(*) FROM @T d WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(d.items) e(v) WHERE e.v->>''score'' = ''12'')', 'pushed'),
	('SELECT e.kind, count(*) FILTER (WHERE e.score = ''1.50''), count(*) FILTER (WHERE e.score IS NULL) FROM @T d CROSS JOIN LATERAL jsonb_to_recordset(d.items) e(kind text, score text) GROUP BY 1', 'pushed'),
	('SELECT e.kind, avg(e.score::float8) FROM @T d CROSS JOIN LATERAL jsonb_to_recordset(d.items) e(kind text, score text) WHERE e.score ~ ''^[0-9.]+$'' GROUP BY 1', 'pushed'),
	-- the text of a path of the document
	('SELECT d.doc->>''label'' AS label, count(*) FROM @T d GROUP BY 1', 'pushed'),
	('SELECT count(*) FROM @T d WHERE d.doc->>''label'' = ''1.50''', 'pushed'),
	('SELECT count(*) FROM @T d WHERE d.doc->>''label'' IN (''true'', ''12'', ''100'')', 'pushed'),
	('SELECT length(d.doc->>''label'') AS len, count(*) FROM @T d GROUP BY 1', 'pushed'),
	('SELECT d.metrics_a->>''k1'' AS v, count(*) FROM @T d GROUP BY 1', 'pushed'),
	('SELECT d.grp, count(*) FROM @T d WHERE d.metrics_a->>''k2'' ~ ''^[0-9]'' GROUP BY 1', 'pushed'),
	-- tests of a member of a free-key object that the source can run on the encoded text
	('SELECT d.grp, count(*) FROM @T d WHERE d.metrics_a->>''k1'' = ''7'' GROUP BY 1', 'pushed'),
	('SELECT count(*) FROM @T d WHERE d.metrics_a->>''k1'' IN (''7'', ''true'', ''1.50'')', 'pushed'),
	('SELECT count(*) FROM @T d WHERE d.metrics_a->>''k2'' LIKE ''1%''', 'pushed'),
	-- the tests of JSON values keep the normal plan where the text cannot tell the type: "12" and 12 are different there, != and ! are unknown for a number
	('SELECT count(*) FROM @T d WHERE d.items @> ''[{"score": "7.5"}]''', 'normal'),
	('SELECT count(*) FROM @T d WHERE jsonb_path_exists(d.items, ''$[*] ? (@.score == "12")'')', 'normal'),
	('SELECT count(*) FROM @T d WHERE jsonb_path_exists(d.items, ''$[*] ? (@.score == "true")'')', 'normal'),
	('SELECT count(*) FROM @T d WHERE jsonb_path_exists(d.items, ''$[*] ? (@.score != "x")'')', 'normal'),
	('SELECT count(*) FROM @T d WHERE jsonb_path_exists(d.items, ''$[*] ? (!(@.score == "x"))'')', 'normal'),
	-- a string no number or boolean prints as is the string member alone
	('SELECT count(*) FROM @T d WHERE jsonb_path_exists(d.items, ''$[*] ? (@.score == "x")'')', 'pushed');

SELECT ord,
       sift_helpers.assert_parity('astext', q, ARRAY['f2_col', 'f1_col', 'f2_tbl', 'f1_tbl']),
       sift_helpers.assert_parity('astext col plan', q, ARRAY['f2_col', 'f1_col'], plan_expect)
FROM a_q ORDER BY ord;

-- a container where the text of a scalar is declared is a value the index cannot hold: the row is read again from the heap as `->>` gives it (agg_text_path_recheck)
CREATE TABLE a_bad_src (id int, doc jsonb);
INSERT INTO a_bad_src SELECT i, CASE i % 3 WHEN 0 THEN '{"label": 1}' WHEN 1 THEN '{"label": "a"}' ELSE '{"label": [1]}' END::jsonb FROM generate_series(1, 90) i;
SELECT flavor, rel FROM sift_helpers.make_twins('a_bad_src', 'id, doc', '{"paths": "doc->label astext"}', prefix => 'a_bad') ORDER BY flavor;
SELECT sift_helpers.assert_parity('container recheck', 'SELECT doc->>''label'', count(*) FROM @T GROUP BY 1', ARRAY['f2_col', 'f1_col', 'f2_tbl', 'f1_tbl']);

DROP TABLE a_t_f2_col, a_t_f1_col, a_t_f2_tbl, a_t_f1_tbl, a_src, a_bad_f2_col, a_bad_f1_col, a_bad_f2_tbl, a_bad_f1_tbl, a_bad_src;
DROP EXTENSION pg_sift_helpers;
