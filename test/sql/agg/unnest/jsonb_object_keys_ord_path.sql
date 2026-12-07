-- Wave I1: jsonb_object_keys, top-level float8 jsonb_path_exists + GROUP BY CASE WHEN,
-- WITH ORDINALITY on JSONB unnests, and ?| / ?& with unshredded / empty / NULL keys on Format 2 and Format 1.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.agg_force = on;

CREATE FUNCTION make_i1(tbl text, f1 bool) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	PERFORM set_config('sift.test_create_format1', f1::text, true);
	EXECUTE format('CREATE TABLE %I (id int, grp int, doc jsonb, subdoc jsonb, arr jsonb, arr_num jsonb, tags jsonb, scalar jsonb, map_mix jsonb) WITH (autovacuum_enabled = false)', tbl);
	EXECUTE format($i$INSERT INTO %I
		SELECT i, i %% 4,
			CASE i %% 8
				WHEN 0 THEN NULL
				WHEN 1 THEN '{}'::jsonb
				WHEN 2 THEN '{"z": 1, "aa": "str", "b": 2.5}'::jsonb
				WHEN 3 THEN jsonb_build_object('aa', i %% 5, 'sub', 4.5)
				ELSE jsonb_build_object('m', i * 0.5, 'zz', -1.25)
			END,
			CASE i %% 5
				WHEN 0 THEN NULL
				WHEN 1 THEN '{}'::jsonb
				WHEN 2 THEN '{"other": 1}'::jsonb
				ELSE jsonb_build_object('sub', jsonb_build_object('z', 1, 'aa', 2))
			END,
			CASE i %% 7
				WHEN 0 THEN NULL
				WHEN 1 THEN '[]'::jsonb
				WHEN 2 THEN '[{"k": "x", "score": 5.5}, {"k": "y", "score": 5.4999999999999999999}]'::jsonb
				WHEN 3 THEN '[{"k": "x", "score": "bad"}, {"k": "z", "score": -1.5}]'::jsonb
				ELSE jsonb_build_array(jsonb_build_object('k', 'a', 'score', (i %% 10) * 0.75), jsonb_build_object('k', 'b', 'score', -2.5))
			END,
			CASE i %% 5
				WHEN 0 THEN NULL
				WHEN 1 THEN '[]'::jsonb
				ELSE jsonb_build_array(jsonb_build_object('k', 'a', 'score', (i %% 10) * 0.5), jsonb_build_object('k', 'b', 'score', -1.5))
			END,
			CASE i %% 5
				WHEN 0 THEN NULL
				WHEN 1 THEN '[]'::jsonb
				ELSE jsonb_build_array('t' || (i %% 3), 't' || ((i + 1) %% 3))
			END,
			CASE i %% 7
				WHEN 0 THEN NULL
				WHEN 1 THEN '{"a": 1, "zz": 2}'::jsonb
				WHEN 2 THEN '["a", "zz"]'::jsonb
				WHEN 3 THEN '"a"'::jsonb
				WHEN 4 THEN '123'::jsonb
				WHEN 5 THEN '{}'::jsonb
				ELSE '{"zz": 9}'::jsonb
			END,
			CASE i %% 7
				WHEN 0 THEN NULL
				WHEN 1 THEN '{"z": 1, "unshredded": 2}'::jsonb
				WHEN 2 THEN '["z", "unshredded"]'::jsonb
				WHEN 3 THEN '"z"'::jsonb
				WHEN 4 THEN '123'::jsonb
				WHEN 5 THEN '{}'::jsonb
				ELSE '{"unshredded": 9}'::jsonb
			END
		FROM generate_series(1, 280) i$i$, tbl);
	EXECUTE format('CREATE INDEX %I ON %I USING sift_col (id, grp, doc, subdoc, arr, arr_num, tags, scalar, map_mix) '
		'WITH (paths = ''doc.* float8, subdoc.sub.* float8, arr[]{k text, score float8}, arr_num[]{k text, score float8}, tags[] text, scalar.a float8, map_mix.* float8'')',
		tbl || '_col', tbl);
END $$;

SELECT make_i1('i1_f2', false), make_i1('i1_f1', true);
VACUUM ANALYZE i1_f2, i1_f1;
SELECT sift._test_index_format('i1_f2_col') AS f2, sift._test_index_format('i1_f1_col') AS f1;

-- Non-object errors for jsonb_object_keys (separate small table)
CREATE TABLE i1_err (id int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO i1_err VALUES (1, '{"a": 1}'), (2, '[1, 2]');
CREATE INDEX i1_err_col ON i1_err USING sift_col (id, doc) WITH (paths = 'doc.* float8');
VACUUM ANALYZE i1_err;
CREATE TABLE i1_err_f1 (id int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO i1_err_f1 VALUES (1, '{"a": 1}'), (2, '123');
SET sift.test_create_format1 = on;
CREATE INDEX i1_err_f1_col ON i1_err_f1 USING sift_col (id, doc) WITH (paths = 'doc.* float8');
SET sift.test_create_format1 = off;
VACUUM ANALYZE i1_err_f1;

CREATE TABLE qs (ord serial, label text, q text);
INSERT INTO qs (label, q) VALUES
	('object_keys basic',        'SELECT k, count(*) AS c FROM $T CROSS JOIN LATERAL jsonb_object_keys(doc) AS k GROUP BY 1'),
	('object_keys sub',          'SELECT k, count(*) AS c FROM $T CROSS JOIN LATERAL jsonb_object_keys(subdoc -> ''sub'') AS k GROUP BY 1'),
	('object_keys exists',       'SELECT count(*) AS c FROM $T WHERE EXISTS (SELECT 1 FROM jsonb_object_keys(doc) AS k WHERE k = ''z'')'),
	('object_keys ord',          'SELECT t.k, t.ord, count(*) AS c FROM $T CROSS JOIN LATERAL jsonb_object_keys(doc) WITH ORDINALITY AS t(k, ord) GROUP BY 1, 2'),
	('object_keys left ord',     'SELECT t.ord, count(*) AS c, sum(t.ord) AS s FROM $T LEFT JOIN LATERAL jsonb_object_keys(doc) WITH ORDINALITY AS t(k, ord) ON true GROUP BY 1'),
	('object_keys ord filter',   'SELECT t.k, count(*) AS c FROM $T CROSS JOIN LATERAL jsonb_object_keys(doc) WITH ORDINALITY AS t(k, ord) WHERE t.ord = 1 GROUP BY 1'),
	('object_keys ord agg',      'SELECT grp, sum(t.ord) AS s, count(*) FILTER (WHERE t.ord = 2) AS c2 FROM $T LEFT JOIN LATERAL jsonb_object_keys(doc) WITH ORDINALITY AS t(k, ord) ON true GROUP BY 1'),
	('each left ord',            'SELECT t.k, t.ord, count(*) AS c FROM $T LEFT JOIN LATERAL jsonb_each(doc) WITH ORDINALITY AS t(k, v, ord) ON true GROUP BY 1, 2'),
	('each_text ord',            'SELECT t.k, t.ord, count(*) AS c FROM $T CROSS JOIN LATERAL jsonb_each_text(doc) WITH ORDINALITY AS t(k, v, ord) WHERE t.ord = 2 GROUP BY 1, 2'),
	('recordset left ord',       'SELECT t.k, t.ord, round(sum(t.score)::numeric, 2) AS s FROM $T LEFT JOIN LATERAL ROWS FROM (jsonb_to_recordset(arr_num) AS (k text, score float8)) WITH ORDINALITY AS t(k, score, ord) ON true GROUP BY 1, 2'),
	('array_elements left ord',  'SELECT t.elem->>''k'' AS k, t.ord, count(*) AS c FROM $T LEFT JOIN LATERAL jsonb_array_elements(arr) WITH ORDINALITY AS t(elem, ord) ON true GROUP BY 1, 2'),
	('elems members ord first',   'SELECT t.ord, t.elem->>''k'' AS k, sum((t.elem->>''score'')::float8) FILTER (WHERE t.ord <= 2) AS s FROM $T CROSS JOIN LATERAL jsonb_array_elements(arr_num) WITH ORDINALITY AS t(elem, ord) GROUP BY 1, 2'),
	('elems members ord last',    'SELECT t.elem->>''k'' AS k, sum((t.elem->>''score'')::float8) AS s, sum(t.ord) AS so FROM $T LEFT JOIN LATERAL ROWS FROM (jsonb_array_elements(arr_num)) WITH ORDINALITY AS t(elem, ord) ON true GROUP BY 1'),
	('array_elems_text ord',     'SELECT t.v, t.ord, count(*) AS c FROM $T LEFT JOIN LATERAL jsonb_array_elements_text(tags) WITH ORDINALITY AS t(v, ord) ON true GROUP BY 1, 2'),
	('path top float8 case',     'SELECT CASE WHEN jsonb_path_exists(arr, ''$[*] ? (@.score >= 5.5)'') THEN ''hi'' ELSE ''lo'' END AS b, count(*) FILTER (WHERE jsonb_path_exists(arr, ''$[*] ? (@.score >= 5.5)'')) AS hits, count(*) AS tot FROM $T GROUP BY 1'),
	('path top neg float case',  'SELECT CASE WHEN arr @? ''$[*] ? (@.score <= -1.5)'' THEN 1 ELSE 0 END AS b, count(*) AS c FROM $T GROUP BY 1'),
	('path top strict silent',   'SELECT count(*) AS c FROM $T WHERE jsonb_path_exists(arr, ''strict $[*] ? (@.score >= 5.5)'', ''{}'', true)'),
	('map exists any',           'SELECT count(*) AS c FROM $T WHERE map_mix ?| ARRAY[''z'', ''unshredded'']'),
	('map exists all',           'SELECT count(*) AS c FROM $T WHERE map_mix ?& ARRAY[''z'', ''unshredded'']'),
	('map is false any',         'SELECT count(*) AS c FROM $T WHERE (map_mix ?| ARRAY[''z'', ''unshredded'']) IS FALSE'),
	('map is not true any',      'SELECT count(*) AS c FROM $T WHERE (map_mix ?| ARRAY[''z'', ''unshredded'']) IS NOT TRUE'),
	('map is not false any',     'SELECT count(*) AS c FROM $T WHERE (map_mix ?| ARRAY[''z'', ''unshredded'']) IS NOT FALSE'),
	('map empty any',            'SELECT count(*) AS c FROM $T WHERE map_mix ?| ARRAY[]::text[]'),
	('map empty all',            'SELECT count(*) AS c FROM $T WHERE map_mix ?& ARRAY[]::text[]'),
	('map null elem any',        'SELECT count(*) AS c FROM $T WHERE map_mix ?| ARRAY[''z'', NULL]::text[]'),
	('map null elem all',        'SELECT count(*) AS c FROM $T WHERE map_mix ?& ARRAY[''z'', NULL]::text[]'),
	('scalar mixed any',         'SELECT count(*) AS c FROM $T WHERE scalar ?| ARRAY[''a'', ''zz'']'),
	('scalar mixed all',         'SELECT count(*) AS c FROM $T WHERE scalar ?& ARRAY[''a'', ''zz'']'),
	('scalar empty any',         'SELECT count(*) AS c FROM $T WHERE scalar ?| ARRAY[]::text[]'),
	('scalar empty all',         'SELECT count(*) AS c FROM $T WHERE scalar ?& ARRAY[]::text[]'),
	('scalar any null',          'SELECT count(*) AS c FROM $T WHERE scalar ?| ARRAY[''a'', NULL]::text[]'),
	('scalar all null',          'SELECT count(*) AS c FROM $T WHERE scalar ?& ARRAY[''a'', NULL]::text[]'),
	('scalar not empty any',     'SELECT count(*) AS c FROM $T WHERE NOT (scalar ?| ARRAY[]::text[])'),
	('scalar not empty all',     'SELECT count(*) AS c FROM $T WHERE NOT (scalar ?& ARRAY[]::text[])');

SELECT tb.name, q.ord, q.label, sift_helpers.agg_check_outcome(replace(q.q, '$T', tb.name)) AS outcome
FROM (VALUES (1, 'i1_f2'), (2, 'i1_f1')) tb(ord, name), qs q
ORDER BY tb.ord, q.ord;

-- Float8 jsonb_path_exists / @? boundary rows combined with LATERAL unnest / recordset / array_elements / WITH ORDINALITY
CREATE FUNCTION make_lat(tbl text, f1 bool, use_table bool) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	PERFORM set_config('sift.test_create_format1', f1::text, true);
	IF use_table THEN
		EXECUTE format('CREATE TABLE %I (id int, arr jsonb, arr_num jsonb, tags text[]) USING sift_table WITH (autovacuum_enabled = false)', tbl);
	ELSE
		EXECUTE format('CREATE TABLE %I (id int, arr jsonb, arr_num jsonb, tags text[]) WITH (autovacuum_enabled = false)', tbl);
	END IF;
	EXECUTE format($i$INSERT INTO %I VALUES
		(1, '[{"k": "x", "score": 5.5}]', '[{"k": "x", "score": 5.5}]', ARRAY['t1', 't2']),
		(2, '[{"k": "y", "score": 5.4999999999999999999}]', '[{"k": "y", "score": 5.4999999999999999999}]', ARRAY['t1', 't3']);
		INSERT INTO %I SELECT i, '[{"k": "a", "score": 1.0}]', '[{"k": "a", "score": 1.0}]', ARRAY['t1'] FROM generate_series(3, 400) i;$i$, tbl, tbl);
	IF NOT use_table THEN
		EXECUTE format('CREATE INDEX %I ON %I USING sift_col (id, arr, arr_num, tags) WITH (paths = ''arr[]{k text, score float8}, arr_num[]{k text, score float8}'')',
			tbl || '_col', tbl);
	END IF;
END $$;

SELECT make_lat('lat_f2', false, false), make_lat('lat_f1', true, false);
VACUUM (FREEZE, ANALYZE) lat_f2, lat_f1;

CREATE TABLE lat_qs (ord serial, label text, q text);
INSERT INTO lat_qs (label, q) VALUES
	('unnest where > 5.5',        'SELECT tag, count(*) AS c FROM $T CROSS JOIN LATERAL unnest(tags) AS tag WHERE jsonb_path_exists(arr, ''$[*] ? (@.score > 5.5)'') GROUP BY 1'),
	('unnest filter >= 5.5',      'SELECT tag, count(*) FILTER (WHERE jsonb_path_exists(arr, ''$[*] ? (@.score >= 5.5)'')) AS c FROM $T CROSS JOIN LATERAL unnest(tags) AS tag GROUP BY 1'),
	('unnest is false > 5.5',     'SELECT tag, count(*) AS c FROM $T CROSS JOIN LATERAL unnest(tags) AS tag WHERE (arr @? ''$[*] ? (@.score > 5.5)'') IS FALSE AND id <= 3 GROUP BY 1'),
	('unnest case >= 5.5',        'SELECT CASE WHEN jsonb_path_exists(arr, ''$[*] ? (@.score >= 5.5)'') THEN ''hi'' ELSE ''lo'' END AS b, tag, count(*) AS c FROM $T CROSS JOIN LATERAL unnest(tags) AS tag GROUP BY 1, 2'),
	('elems ord where > 5.5',     'SELECT t.elem->>''k'' AS k, t.ord, count(*) AS c FROM $T CROSS JOIN LATERAL jsonb_array_elements(arr) WITH ORDINALITY AS t(elem, ord) WHERE jsonb_path_exists(arr, ''$[*] ? (@.score > 5.5)'') GROUP BY 1, 2'),
	('elems ord filter >= 5.5',   'SELECT t.elem->>''k'' AS k, t.ord, count(*) FILTER (WHERE jsonb_path_exists(arr, ''$[*] ? (@.score >= 5.5)'')) AS c FROM $T CROSS JOIN LATERAL jsonb_array_elements(arr) WITH ORDINALITY AS t(elem, ord) GROUP BY 1, 2'),
	('recset ord where > 5.5',    'SELECT t.k, t.ord, count(*) AS c FROM $T CROSS JOIN LATERAL ROWS FROM (jsonb_to_recordset(arr_num) AS (k text, score float8)) WITH ORDINALITY AS t(k, score, ord) WHERE jsonb_path_exists(arr, ''$[*] ? (@.score > 5.5)'') GROUP BY 1, 2'),
	('recset ord filter >= 5.5',  'SELECT t.k, t.ord, count(*) FILTER (WHERE jsonb_path_exists(arr, ''$[*] ? (@.score >= 5.5)'')) AS c FROM $T CROSS JOIN LATERAL ROWS FROM (jsonb_to_recordset(arr_num) AS (k text, score float8)) WITH ORDINALITY AS t(k, score, ord) GROUP BY 1, 2');

SELECT tb.name, q.ord, q.label, sift_helpers.agg_check_outcome(replace(q.q, '$T', tb.name)) AS outcome
FROM (VALUES (1, 'lat_f2'), (2, 'lat_f1')) tb(ord, name), lat_qs q
ORDER BY tb.ord, q.ord;

SELECT make_lat('lat_tbl', false, true);
VACUUM (FREEZE, ANALYZE) lat_tbl;
SELECT q.ord, q.label, sift_helpers.agg_check_outcome(replace(q.q, '$T', 'lat_tbl')) AS outcome
FROM lat_qs q ORDER BY q.ord;
DROP TABLE lat_tbl;

DROP TABLE lat_qs, lat_f2, lat_f1;
DROP FUNCTION make_lat(text, bool, bool);

-- Error parity on non-object jsonb_object_keys & strict non-array jsonpath
SELECT sift_helpers.agg_check_outcome('SELECT k, count(*) FROM i1_err CROSS JOIN LATERAL jsonb_object_keys(doc) AS k GROUP BY 1') AS err_array_f2;
SELECT sift_helpers.agg_check_outcome('SELECT k, count(*) FROM i1_err_f1 CROSS JOIN LATERAL jsonb_object_keys(doc) AS k GROUP BY 1') AS err_scalar_f1;
SELECT sift_helpers.agg_check_outcome('SELECT count(*) FROM i1_err WHERE jsonb_path_exists(doc, ''strict $[*] ? (@.score >= 5.5)'', ''{}'', false)') AS err_strict_f2;

-- Plan checks
EXPLAIN (COSTS OFF) SELECT k, count(*) FROM i1_f2 CROSS JOIN LATERAL jsonb_object_keys(doc) AS k GROUP BY 1;
EXPLAIN (COSTS OFF) SELECT t.k, t.ord, count(*) FROM i1_f2 CROSS JOIN LATERAL jsonb_object_keys(doc) WITH ORDINALITY AS t(k, ord) GROUP BY 1, 2;
EXPLAIN (COSTS OFF) SELECT CASE WHEN jsonb_path_exists(arr, '$[*] ? (@.score >= 5.5)') THEN 'hi' ELSE 'lo' END, count(*) FROM i1_f2 GROUP BY 1;
EXPLAIN (COSTS OFF) SELECT count(*) FROM i1_f2 WHERE doc ?| ARRAY['z', 'unshredded'];
EXPLAIN (COSTS OFF) SELECT count(*) FROM i1_f2 WHERE scalar ?| ARRAY['a', 'zz'];

DROP TABLE qs, i1_err, i1_err_f1, i1_f2, i1_f1;
DROP FUNCTION make_i1(text, bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
