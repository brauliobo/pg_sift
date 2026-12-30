SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 100;
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;

CREATE TABLE events (parent_id int, status int, event_date date, deleted_at date, doc jsonb);
INSERT INTO events
SELECT i % 13, i % 3, date '2024-01-01' + i % 270, CASE WHEN i % 7 = 0 THEN date '2024-01-01' END,
       CASE i % 8
         WHEN 0 THEN NULL
         WHEN 1 THEN '{}'::jsonb
         WHEN 2 THEN '["flag_a"]'::jsonb
         ELSE jsonb_build_object('flag_a', CASE i % 8
                WHEN 3 THEN 'null'::jsonb WHEN 4 THEN '4'::jsonb WHEN 5 THEN '["flag_a"]'::jsonb
                ELSE to_jsonb('kind'::text) END,
              'value_num', CASE WHEN i % 2 = 0 THEN to_jsonb(i % 5) ELSE to_jsonb((i % 5)::text) END,
              'counter_a', CASE i % 8 WHEN 3 THEN 3.99999999999999999 WHEN 4 THEN 4.00000000000000001 ELSE 4 END,
              'items', jsonb_build_array(jsonb_build_object('kind', 'kind', 'value_num', CASE i % 8 WHEN 3 THEN 3.99999999999999999 WHEN 4 THEN 4.00000000000000001 ELSE i % 8 END)))
       END
FROM generate_series(1, 512) i;
CREATE TABLE facts (LIKE events);
INSERT INTO facts SELECT * FROM events;
CREATE INDEX ON facts USING sift_col (parent_id, status, event_date, deleted_at, doc)
  WITH (paths = 'doc.flag_a text, doc.value_num float8, doc.counter_a float8, doc.items[]{kind astext, value_num float8}');
CREATE TABLE orders (LIKE events) USING sift_table;
SELECT sift.table_set_paths('orders', 'doc', 'doc.flag_a text, doc.value_num float8, doc.counter_a float8, doc.items[]{kind astext, value_num float8}') \gset
INSERT INTO orders SELECT * FROM events;
VACUUM (FREEZE, ANALYZE) facts, orders;

DO $$
DECLARE
  q text;
  rel text;
  expected_pushes text[];
  plan jsonb;
  differs boolean;
BEGIN
  FOR q, expected_pushes IN VALUES
    ($q$SELECT doc['flag_a'] AS flag_a, count(*) FROM %I GROUP BY 1$q$, ARRAY['facts', 'orders']),
    ($q$SELECT doc -> 'flag_a' AS flag_a, count(*) FROM %I GROUP BY 1$q$, ARRAY['facts', 'orders']),
    ($q$SELECT status, count(*) FROM %I WHERE (doc ->> 'value_num')::int = 4 GROUP BY 1$q$, ARRAY['facts', 'orders']),
    ($q$SELECT count(*) FROM %I WHERE doc IS NULL$q$, ARRAY['facts', 'orders']),
    ($q$SELECT count(*) FROM %I WHERE doc IS NOT NULL$q$, ARRAY['facts', 'orders']),
    ($q$SELECT status, count(*) FROM %I WHERE NOT (doc @> '{"flag_a":"kind"}') GROUP BY 1$q$, ARRAY['facts', 'orders']),
    ($q$SELECT count(*) FROM %I WHERE doc @> '{"counter_a":4}'$q$, ARRAY['facts', 'orders']),
    ($q$SELECT status, count(*) FROM %I WHERE jsonb_path_exists(doc, '$.items[*] ? (@.kind == "kind" && @.value_num >= 4)')
       GROUP BY 1$q$, ARRAY['facts', 'orders']),
    ($q$SELECT status, count(*) FROM %I WHERE doc @? '$.items[*] ? (@.kind == "kind")'
       GROUP BY 1$q$, ARRAY['facts', 'orders']),
    ($q$SELECT sum((doc ->> 'value_num')::float8) FILTER (WHERE doc ? 'flag_a'),
       count(*) FILTER (WHERE doc ? 'flag_a') FROM %I$q$, ARRAY['facts', 'orders']),
    ($q$SELECT count(*) FROM %I$q$, ARRAY['facts', 'orders']),
    ($q$SELECT count(*) FROM %I WHERE deleted_at IS NULL$q$, ARRAY['facts', 'orders']),
    ($q$SELECT parent_id, date_trunc('month', event_date)::date AS event_date, count(*) FROM %I
       WHERE deleted_at IS NULL AND EXISTS (SELECT FROM jsonb_to_recordset(doc -> 'items') items(kind text, value_num float8)
       WHERE kind = 'kind' AND value_num >= 4) GROUP BY 1, 2$q$, ARRAY['facts', 'orders']),
    ($q$SELECT tenants.tenant_id, items.kind, avg(items.value_num) FROM %I AS events
       JOIN (VALUES (1, daterange('2024-01-01', '2024-07-01')), (2, daterange('2024-04-01', '2024-10-01')))
         tenants(tenant_id, event_date) ON events.event_date <@ tenants.event_date
       CROSS JOIN LATERAL jsonb_to_recordset(events.doc -> 'items') items(kind text, value_num float8) GROUP BY 1, 2$q$, ARRAY['facts', 'orders'])
  LOOP
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'CREATE TEMP TABLE dims ON COMMIT DROP AS ' || format(q, 'events');
    FOREACH rel IN ARRAY ARRAY['facts', 'orders'] LOOP
      PERFORM set_config('sift.enable_agg', 'off', true);
      EXECUTE format('CREATE TEMP TABLE dim_a ON COMMIT DROP AS %s', format(q, rel));
      EXECUTE 'SELECT EXISTS (TABLE dims EXCEPT ALL TABLE dim_a) OR EXISTS (TABLE dim_a EXCEPT ALL TABLE dims)' INTO differs;
      IF differs THEN RAISE EXCEPTION 'heap parity failed for %', format(q, rel); END IF;

      PERFORM set_config('sift.enable_agg', 'on', true);
      EXECUTE 'EXPLAIN (FORMAT JSON) ' || format(q, rel) INTO plan;
      IF rel = ANY (expected_pushes) AND NOT jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")') THEN
        RAISE EXCEPTION 'expected pushdown for %', format(q, rel);
      END IF;
      EXECUTE format('CREATE TEMP TABLE tenants ON COMMIT DROP AS %s', format(q, rel));
      EXECUTE 'SELECT EXISTS (TABLE dim_a EXCEPT ALL TABLE tenants) OR EXISTS (TABLE tenants EXCEPT ALL TABLE dim_a)' INTO differs;
      IF differs THEN RAISE EXCEPTION 'pushdown parity failed for %', format(q, rel); END IF;
      DROP TABLE dim_a, tenants;
    END LOOP;
    DROP TABLE dims;
  END LOOP;
END
$$;

DROP TABLE events, facts, orders;
