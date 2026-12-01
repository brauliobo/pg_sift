BEGIN;
CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE SCHEMA opt_window;
SET LOCAL search_path = opt_window, public;
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = off;
SET LOCAL enable_indexonlyscan = off;

CREATE TABLE dim_a (id int);
INSERT INTO dim_a VALUES (1), (2), (3), (31), (NULL);
CREATE TABLE events (id int, parent_id int, label text, counter_a int, value_num numeric(12,2), metrics jsonb);
INSERT INTO events
SELECT i, NULLIF(i % 19, 0), (ARRAY['k_a', 'K_A', 'k_b', 'k_á', NULL])[1 + i % 5],
       NULLIF(i % 9, 0), CASE WHEN i % 7 <> 0 THEN i % 29 END,
       CASE WHEN i % 11 <> 0 THEN jsonb_build_object('m1', CASE i % 4 WHEN 0 THEN '5.0'::numeric WHEN 1 THEN '5'::numeric
                                                            WHEN 2 THEN '5.00000000000000000001'::numeric END)
            || CASE i % 6 WHEN 0 THEN '{"m2":null}'::jsonb WHEN 1 THEN '{"m2":"5.0"}'::jsonb ELSE '{}'::jsonb END END
FROM generate_series(1, 480) AS g(i);
INSERT INTO events (id, metrics) VALUES
  (481, '["m2", {"m1":5.0}]'), (482, '"m2"'), (483, '{"m1":[5.0]}'),
  (484, jsonb_build_object(repeat('k', 300), 1));
CREATE TABLE facts (LIKE events);
INSERT INTO facts SELECT * FROM events;
CREATE INDEX facts_col ON facts USING sift_col (id, parent_id, label, counter_a, value_num, metrics)
  WITH (paths = 'metrics.* float8');
CREATE TABLE orders (LIKE events) USING sift_table;
SELECT sift.table_set_paths('orders', 'metrics', 'metrics.* float8');
INSERT INTO orders SELECT * FROM events;
ANALYZE events, facts, orders, dim_a;

DO $$
DECLARE
  stmt text;
  source text;
  baseline text[];
  actual text[];
  r record;
  plan text;
  pushed boolean;
  detail boolean;
  pattern text;
BEGIN
  FOREACH stmt IN ARRAY ARRAY[
    'SELECT label,id FROM %I ORDER BY label NULLS FIRST,id LIMIT 20',
    'SELECT label,id FROM %I ORDER BY label COLLATE "C" DESC NULLS LAST,id LIMIT 20',
    'SELECT label FROM %I ORDER BY label COLLATE "C" NULLS FIRST FETCH FIRST 20 ROWS WITH TIES',
    'SELECT * FROM (SELECT label,id,counter_a,dense_rank() OVER (PARTITION BY label ORDER BY counter_a DESC NULLS FIRST) AS n FROM %I) s WHERE n <= 2 ORDER BY id',
    'SELECT DISTINCT parent_id,first_value(value_num) OVER (PARTITION BY parent_id ORDER BY counter_a DESC NULLS FIRST,id) AS v FROM %I ORDER BY parent_id',
    'SELECT d.id,(SELECT id FROM %I WHERE parent_id = d.id ORDER BY counter_a DESC NULLS FIRST,id LIMIT 1) FROM dim_a d ORDER BY d.id',
    'SELECT d.id AS parent_id,s.id,s.value_num FROM dim_a d CROSS JOIN LATERAL (SELECT id,value_num FROM %I WHERE parent_id = d.id ORDER BY value_num DESC NULLS LAST,id LIMIT 3) s ORDER BY d.id,s.id',
    'SELECT d.id AS parent_id,s.id,s.value_num FROM dim_a d LEFT JOIN LATERAL (SELECT id,value_num FROM %I WHERE parent_id = d.id ORDER BY counter_a DESC NULLS FIRST,id LIMIT 3) s ON true ORDER BY d.id,s.id',
    'SELECT metrics->>''m1'' AS k,count(*) FROM %I GROUP BY 1 ORDER BY 1',
    'SELECT metrics ? ''m2'' AS k,count(*) FROM %I GROUP BY 1 ORDER BY 1',
    'SELECT parent_id,count(*) FROM %I WHERE metrics ? ''m2'' GROUP BY 1 ORDER BY 1',
    'SELECT jsonb_typeof(metrics->''m2'') AS k,count(*) FROM %I GROUP BY 1 ORDER BY 1',
    'SELECT parent_id,count(*) FROM %I WHERE metrics @> ''{"m1":5.0}'' GROUP BY 1 ORDER BY 1',
    'SELECT r.key,sum((r.value #>> ''{}'')::numeric) FROM %I e, jsonb_each(e.metrics) r WHERE e.id <= 480 GROUP BY 1 ORDER BY 1'
  ] LOOP
    pattern := CASE
      WHEN stmt LIKE '%WITH TIES' THEN 'Includes Ties: true'
      WHEN stmt LIKE '%LIMIT 20' THEN 'Row Bound: 20'
      WHEN stmt LIKE '%dense_rank%' THEN 'dense_rank <= 2'
      WHEN stmt LIKE '%first_value%' THEN 'Custom Scan \(Sift (Window|Distinct On)\)'
      WHEN stmt ~ 'LIMIT [13]\)' THEN 'Aggregates: array_agg'
      WHEN stmt LIKE '%jsonb_each%' THEN 'Expansion: Lateral jsonb_each'
      ELSE 'JSONB Fields Read:'
    END;
    SET LOCAL enable_seqscan = on;
    baseline := ARRAY[]::text[];
    FOR r IN EXECUTE format(stmt, 'events') LOOP
      baseline := array_append(baseline, r::text);
    END LOOP;
    SET LOCAL enable_seqscan = off;
    FOREACH source IN ARRAY ARRAY['facts', 'orders'] LOOP
      pushed := false;
      detail := false;
      FOR plan IN EXECUTE 'EXPLAIN (COSTS OFF) ' || format(stmt, source) LOOP
        pushed := pushed OR plan ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Top-N|Window|Distinct On)\)';
        detail := detail OR plan ~ pattern;
      END LOOP;
      IF NOT (pushed AND detail) THEN
        RAISE EXCEPTION 'pushdown missing on % for %', source, stmt;
      END IF;
      actual := ARRAY[]::text[];
      FOR r IN EXECUTE format(stmt, source) LOOP
        actual := array_append(actual, r::text);
      END LOOP;
      IF baseline IS DISTINCT FROM actual THEN
        RAISE EXCEPTION 'result mismatch on % for %', source, stmt;
      END IF;
    END LOOP;
  END LOOP;
END $$;
ROLLBACK;
