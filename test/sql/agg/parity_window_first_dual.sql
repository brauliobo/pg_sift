BEGIN;
SET LOCAL client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE SCHEMA parity_window_first;
SET LOCAL search_path = parity_window_first, public;
SET LOCAL jit = off;
SET LOCAL work_mem = '64kB';
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = off;
SET LOCAL enable_indexonlyscan = off;
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL parallel_setup_cost = 0;
SET LOCAL parallel_tuple_cost = 0;
SET LOCAL min_parallel_table_scan_size = 0;
SET LOCAL parallel_leader_participation = off;
SET LOCAL seq_page_cost = 1000;

CREATE TABLE events (id int, tenant_id int, set_id int, counter_a bigint, value_num numeric(18,4), label text COLLATE "C");
INSERT INTO events
SELECT i, CASE WHEN i <= 5000 THEN 1 WHEN i <= 5012 THEN 0 ELSE 2 + i % 400 END, NULLIF(i % 17, 0),
       CASE WHEN i % 13 <> 0 THEN (9000000000000000000 - i::bigint) * CASE WHEN i % 3 = 0 THEN -1 ELSE 1 END END,
       CASE WHEN i % 19 = 0 THEN 'NaN'::numeric WHEN i % 11 <> 0 THEN (i % 317 - 158) / 32.0 END,
       CASE WHEN i % 7 <> 0 THEN repeat(chr(97 + i % 26), i % 157) END
FROM generate_series(1, 10000) AS i;
CREATE TABLE facts AS TABLE events;
CREATE TABLE orders WITH (parallel_workers = 2) AS TABLE events;
CREATE INDEX facts_col ON facts USING sift_col (tenant_id, id, set_id, counter_a, value_num, label)
  WITH (key_order = 'tenant_id, id');
CREATE INDEX orders_col ON orders USING sift_col (id, tenant_id, set_id, counter_a, value_num)
  WITH (key_order = 'id');
ANALYZE events, facts, orders;

DO $$
DECLARE
  stmt text;
  source text;
  pattern text;
  workers int;
  input_bound int;
  baseline text[];
  actual text[];
  plan text;
  run_memory text;
  line record;
BEGIN
  FOR stmt, source, pattern, workers, input_bound, run_memory IN VALUES
    ('SELECT * FROM (SELECT id,tenant_id,row_number() OVER (PARTITION BY tenant_id ORDER BY label DESC NULLS LAST,id) AS counter_b FROM %I) s WHERE counter_b <= 3 ORDER BY tenant_id,counter_b',
     'facts', 'Sift Window', 0, NULL::int, '4MB'),
    ('SELECT id,tenant_id,avg(value_num) OVER w,var_pop(value_num) OVER w,lag(value_num) OVER w FROM %I WINDOW w AS (PARTITION BY tenant_id ORDER BY id) ORDER BY tenant_id,id LIMIT 7',
     'facts', 'Sift Window', 0, 8, '64kB'),
    ('SELECT id,tenant_id,avg(counter_a) OVER w,rank() OVER w FROM %I WINDOW w AS (PARTITION BY tenant_id ORDER BY set_id DESC NULLS LAST,id) ORDER BY tenant_id,set_id DESC NULLS LAST,id LIMIT 7',
     'facts', 'Execution Threads', 2, 512, '64kB'),
    ('SELECT id,tenant_id,avg(counter_a) OVER w,lead(counter_a,2,-1) OVER w FROM %I WINDOW w AS (PARTITION BY tenant_id ORDER BY set_id DESC NULLS LAST,id) ORDER BY tenant_id,set_id DESC NULLS LAST,id LIMIT 7 OFFSET 13',
     'facts', 'Execution Threads', 2, 5012, '64kB'),
    ('SELECT id,tenant_id,sum(value_num) OVER w,min(value_num) OVER w,lead(value_num) OVER w FROM %I WINDOW w AS (PARTITION BY tenant_id ORDER BY set_id DESC NULLS LAST,id) ORDER BY tenant_id,id',
     'orders', 'Window Regroup Spilled: true', 0, NULL::int, '64kB'),
    ('SELECT tenant_id,count(*) OVER w,avg(value_num) OVER w,var_pop(counter_a) OVER w FROM %I WHERE tenant_id = 1 WINDOW w AS (PARTITION BY tenant_id ORDER BY tenant_id) LIMIT 7',
     'facts', 'Sift Window', 0, 5000, '64kB'),
    ('SELECT id,tenant_id,sum(counter_a) OVER w,count(counter_a) OVER w FROM %I WINDOW w AS (PARTITION BY tenant_id ORDER BY set_id) ORDER BY tenant_id,id',
     'orders', 'Window Regroup Spilled: true', 0, NULL::int, '64kB'),
    ('SELECT DISTINCT ON (set_id + 0,tenant_id) set_id + 0 AS set_id,tenant_id,id,label FROM %I ORDER BY set_id DESC NULLS FIRST,tenant_id,id DESC LIMIT 11 OFFSET 3',
     'orders', 'Worker Row Bound: 14', 2, NULL::int, '64kB')
  LOOP
    SET LOCAL enable_seqscan = on;
    PERFORM set_config('seq_page_cost', CASE WHEN stmt LIKE 'SELECT DISTINCT ON%' THEN '1' ELSE '1000' END, true);
    EXECUTE format('SELECT ARRAY(SELECT r::text FROM (%s) r)', format(stmt, 'events')) INTO baseline;
    PERFORM set_config('enable_seqscan', CASE WHEN stmt LIKE 'SELECT DISTINCT ON%' THEN 'on' ELSE 'off' END, true);
    PERFORM set_config('max_parallel_workers_per_gather', workers::text, true);
    PERFORM set_config('work_mem', '4MB', true);
    EXECUTE 'PREPARE parity_window AS ' || format(stmt, source);
    EXECUTE 'EXPLAIN EXECUTE parity_window';
    PERFORM set_config('work_mem', run_memory, true);
    plan := '';
    FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) EXECUTE parity_window' LOOP
      plan := plan || line."QUERY PLAN" || E'\n';
    END LOOP;
    IF plan !~ pattern THEN
      RAISE EXCEPTION 'plan missing % for %: %', pattern, stmt, plan;
    END IF;
    IF stmt LIKE 'SELECT DISTINCT ON%' AND
       (plan !~ 'Workers Launched: [1-9]' OR coalesce(substring(plan FROM 'Gather [(]actual rows=(\d+)')::int, 29) > 28) THEN
      RAISE EXCEPTION 'DISTINCT ON worker bound was not applied: %', plan;
    END IF;
    IF input_bound IS NOT NULL AND coalesce(substring(plan FROM 'Input Rows: (\d+)')::int, input_bound + 1) > input_bound THEN
      RAISE EXCEPTION 'window read past its bound for %: %', stmt, plan;
    END IF;
    actual := ARRAY[]::text[];
    FOR line IN EXECUTE 'EXECUTE parity_window' LOOP
      actual := array_append(actual, line::text);
    END LOOP;
    DEALLOCATE parity_window;
    IF baseline IS DISTINCT FROM actual THEN
      RAISE EXCEPTION 'result mismatch on % for %', source, stmt;
    END IF;
  END LOOP;
END $$;
ROLLBACK;
