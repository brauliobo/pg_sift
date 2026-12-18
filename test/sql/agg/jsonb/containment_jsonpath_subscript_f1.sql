-- Format 1 parity and pushdown for jsonb containment (object and float8 integer),
-- jsonb_path_exists with float8 array elements, and jsonb text-key subscript cast
-- of a map member in WHERE and aggregate expressions. A row whose float8 element equals a jsonpath
-- bound is read from the heap under a lateral unnest too, and a wider integer cast of an integer
-- leaf casts the jsonb of a value the leaf cannot hold (a fraction rounds, a string raises).
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;

CREATE FUNCTION f1j_doc(i int) RETURNS jsonb LANGUAGE sql IMMUTABLE AS $$
  SELECT CASE i % 10
    WHEN 0 THEN NULL
    WHEN 1 THEN '[{"channel": "ch_1", "flag": "ok", "score": 4}]'::jsonb
    WHEN 2 THEN '{"channel": "ch_1", "flag": 1, "score": "4", "n": "7", "items": [{"kind": "k_1", "score": "8"}]}'::jsonb
    WHEN 3 THEN '{"channel": "ch_1", "flag": "ok", "score": 3.99999999999999999, "n": 2.5, "items": [{"kind": "k_1", "score": 7.99999999999999999}]}'::jsonb
    WHEN 4 THEN '{"channel": "ch_1", "flag": "ok", "score": 4.00000000000000001, "items": [{"kind": "k_1", "score": 8.00000000000000001}]}'::jsonb
    WHEN 5 THEN '{"channel": "ch_1", "flag": null, "score": null, "items": [{"kind": "k_1", "score": null}]}'::jsonb
    ELSE jsonb_build_object(
      'channel', 'ch_' || i % 3,
      'flag', CASE WHEN i % 2 = 0 THEN 'ok' ELSE 'no' END,
      'score', CASE WHEN i % 10 = 6 THEN 4 ELSE 1 + i % 6 END,
      'n', i % 4,
      'items', jsonb_build_array(
        jsonb_build_object('kind', 'k_' || i % 3, 'score', 6 + i % 5),
        jsonb_build_object('kind', 'k_' || (i + 1) % 3, 'score', 5 + i % 4)
      )
    )
  END
$$;

CREATE FUNCTION f1j_metrics(i int) RETURNS jsonb LANGUAGE sql IMMUTABLE AS $$
  SELECT CASE i % 8
    WHEN 0 THEN '{}'::jsonb
    WHEN 1 THEN '{"m_total": null}'::jsonb
    WHEN 2 THEN '{"m_total": 1.5}'::jsonb
    ELSE jsonb_build_object('m_total', 1 + (i % 5) * 0.75)
  END
$$;

CREATE FUNCTION f1j_make(tbl text, f1 bool) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
  PERFORM set_config('sift.test_create_format1', f1::text, true);
  EXECUTE format('CREATE TABLE %I (id int, status text, tags text[], doc jsonb, metrics jsonb) WITH (autovacuum_enabled = false)', tbl);
  EXECUTE format('INSERT INTO %I SELECT i, ''st_'' || (i %% 3), ARRAY[''t_'' || (i %% 2), ''t_2''], f1j_doc(i), f1j_metrics(i) FROM generate_series(1, 600) i', tbl);
  EXECUTE format('CREATE INDEX %I ON %I USING sift_col (id, status, tags, doc, metrics) WITH (paths = ''doc.channel text, doc.flag text, doc.score float8, doc.n int4, doc.items[]{kind astext, score float8}, metrics.* float8'')', tbl || '_col', tbl);
END $$;

SELECT f1j_make('f1j_f2', false), f1j_make('f1j_f1', true);
VACUUM (FREEZE, ANALYZE) f1j_f2, f1j_f1;
SELECT sift._test_index_format('f1j_f2_col') AS f2, sift._test_index_format('f1j_f1_col') AS f1;

CREATE TABLE f1j_shapes (n int, label text, q text, min_pg int);
INSERT INTO f1j_shapes VALUES
  (1, 'contains object',
   $q$SELECT count(*) FROM $T WHERE doc @> '{"channel": "ch_1", "flag": "ok"}'$q$, 170000),
  (2, 'contains number',
   $q$SELECT count(*) FROM $T WHERE doc @> '{"score": 4}'$q$, 170000),
  (3, 'jsonpath float',
   $q$SELECT status, count(*) FROM $T WHERE jsonb_path_exists(doc, '$.items[*] ? (@.kind == "k_1" && @.score >= 8)') GROUP BY 1 ORDER BY 1$q$, 170000),
  (4, 'subscript map where',
   $q$SELECT doc['channel'] #>> '{}' AS ch, count(*) AS n, round(avg((metrics['m_total'])::float8)::numeric, 4) AS m FROM $T WHERE (metrics['m_total'])::float8 >= 2 GROUP BY 1 ORDER BY 1 NULLS FIRST$q$, 180000),
  (5, 'jsonpath bound, lateral unnest',
   $q$SELECT tag, count(*) FROM $T CROSS JOIN LATERAL unnest(tags) AS tag WHERE jsonb_path_exists(doc, '$.items[*] ? (@.score > 8)') GROUP BY 1 ORDER BY 1$q$, 170000),
  (6, 'wider integer cast',
   $q$SELECT (doc -> 'n')::int8 AS n, count(*) FROM $T WHERE id % 10 <> 2 GROUP BY 1 ORDER BY 1$q$, 180000),
  (7, 'wider integer cast of a string',
   $q$SELECT (doc -> 'n')::int8 AS n, count(*) FROM $T GROUP BY 1 ORDER BY 1$q$, 170000);

SELECT tbl, n, label,
  CASE WHEN current_setting('server_version_num')::int < min_pg THEN 'scan same'
       ELSE sift_helpers.agg_check_outcome(replace(q, '$T', tbl)) END AS outcome
FROM (VALUES (1, 'f1j_f2'), (2, 'f1j_f1')) t(ord, tbl), f1j_shapes
ORDER BY ord, n;

DROP TABLE f1j_shapes, f1j_f2, f1j_f1;
DROP FUNCTION f1j_make(text, bool), f1j_metrics(int), f1j_doc(int);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
