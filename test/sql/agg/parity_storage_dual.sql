\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
SET seq_page_cost = 100;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET work_mem = '4MB';
SET statement_timeout = '4s';

CREATE TABLE facts (ref_id int, tenant_id int, counter_a bigint, value_num float8,
                    value_txt text COLLATE "C", doc jsonb, items int[]) USING heap;
CREATE TABLE events (LIKE facts INCLUDING ALL) USING heap;
INSERT INTO facts
SELECT i, i / 128, (i % 251) * 1024, (i % 269) * 0.125,
       md5(i::text) || CASE i % 7 WHEN 0 THEN 'alpha beta' WHEN 1 THEN 'beta alpha' ELSE 'alpha' END,
       CASE i % 4 WHEN 0 THEN '{"counter_a":3.00}' WHEN 1 THEN '{"counter_a":3}'
                  WHEN 2 THEN '{"counter_a":9223372036854775808}' ELSE '{}' END::jsonb,
       ARRAY[i % 5, NULL, -i % 13]
FROM generate_series(1, 33024) i;
INSERT INTO events SELECT * FROM facts;
CREATE INDEX events_col ON events USING sift_col (ref_id, tenant_id, counter_a, value_num, value_txt, doc, items)
  WITH (key_order = 'tenant_id, ref_id', paths = 'doc.counter_a int8, items[] int4', preagg = 'off');
VACUUM (FREEZE, ANALYZE) facts, events;
CREATE INDEX events_pa_tenant ON events USING sift_preagg (tenant_id)
  WITH (measures = 'count(*), sum(counter_a) FILTER (WHERE counter_a > 1024)', granularity = 'granule', base = 'events_col');

CREATE FUNCTION pg_temp.storage_same(q text, require_pushdown bool) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE want text; got text; plan jsonb; before_bytes bigint;
BEGIN
  SET LOCAL sift.enable_agg = off;
  want := sift_helpers.sorted_rows(format(q, 'facts'));
  SELECT sum(total_bytes) INTO before_bytes FROM pg_backend_memory_contexts;
  SET LOCAL sift.enable_agg = on;
  got := sift_helpers.sorted_rows(format(q, 'events'));
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || format(q, 'events') INTO plan;
  ASSERT NOT require_pushdown OR sift_helpers.plan_pushed(sift_helpers.plan_text(format(q, 'events')));
  ASSERT (plan #>> '{0,Plan,Shared Hit Blocks}')::int + (plan #>> '{0,Plan,Shared Read Blocks}')::int < 4096;
  ASSERT (plan #>> '{0,Plan,Temp Written Blocks}')::int = 0;
  ASSERT (SELECT sum(total_bytes) - before_bytes FROM pg_backend_memory_contexts) < 8 * 1024 * 1024;
  RETURN got IS NOT DISTINCT FROM want;
END $$;

SELECT pg_temp.storage_same('SELECT tenant_id, max(value_txt), sum(value_num) FROM %I WHERE counter_a IN (1024, 256000) AND value_num > 1 GROUP BY tenant_id', true) AS codec,
       pg_temp.storage_same($q$SELECT count(*) FROM %I WHERE doc @> '{"counter_a":3.0}' AND 2 = ANY(items)$q$, true) AS shred,
       pg_temp.storage_same($q$SELECT count(*) FROM %I WHERE value_txt LIKE '%%alpha%%beta%%' OR value_txt IN ('alpha', 'beta')$q$, true) AS skip,
       pg_temp.storage_same($q$SELECT count(DISTINCT value_txt) FROM %I WHERE value_txt LIKE '%%alpha%%'$q$, true) AS dictionary,
       pg_temp.storage_same('SELECT ref_id, value_txt FROM %I ORDER BY tenant_id, ref_id LIMIT 3', false) AS prefetch,
       pg_temp.storage_same('SELECT tenant_id, count(*), sum(counter_a) FILTER (WHERE counter_a > 1024) FROM %I GROUP BY tenant_id', true) AS projection;

CREATE TABLE orders USING heap AS SELECT ref_id, counter_a, value_num, value_txt FROM facts;
CREATE INDEX orders_col ON orders USING sift_col (ref_id, counter_a, value_num, value_txt)
  WITH (key_order = 'ref_id', sketches = 'kll(value_num(k = 400))');
VACUUM (FREEZE, ANALYZE) orders;
SELECT sift.approx_quantiles('orders_col', 'value_num', ARRAY[0, 1]) =
       (SELECT ARRAY[min(value_num), max(value_num)] FROM facts) AS sketch;
UPDATE orders SET counter_a = -1 WHERE ref_id = 1;
SELECT sift.approx_quantiles('orders_col', 'value_num', ARRAY[0, 1]) =
       (SELECT ARRAY[min(value_num), max(value_num)] FROM facts) AS unrelated_delta;
UPDATE orders SET value_num = 1000 WHERE ref_id = 2;
UPDATE facts SET value_num = 1000 WHERE ref_id = 2;
SELECT (SELECT bytes > 0 FROM sift.index_size_breakdown('orders_col') WHERE category = 'col_delta') AS delta_written,
       sift.approx_quantiles('orders_col', 'value_num', ARRAY[0, 1]) =
       (SELECT ARRAY[min(value_num), max(value_num)] FROM facts) AS target_delta;
DROP TABLE facts, events, orders;
DROP EXTENSION pg_sift_helpers, pg_sift;
