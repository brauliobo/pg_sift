\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
DO $$
BEGIN
    IF current_setting('sift.agg_force', true) IS NOT NULL THEN
        PERFORM set_config('sift.agg_force', 'on', false);
    END IF;
END $$;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
SET work_mem = '1MB';

CREATE FUNCTION pg_temp.check_rows(q text, node text DEFAULT NULL, blocks int DEFAULT 4096)
RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    expected text;
    actual text;
    plan jsonb;
    hj text := current_setting('enable_hashjoin');
    mj text := current_setting('enable_mergejoin');
    nl text := current_setting('enable_nestloop');
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL enable_hashjoin = on;
    SET LOCAL enable_mergejoin = on;
    SET LOCAL enable_nestloop = on;
    expected := sift_helpers.sorted_rows(q, '');
    PERFORM set_config('enable_hashjoin', hj, true);
    PERFORM set_config('enable_mergejoin', mj, true);
    PERFORM set_config('enable_nestloop', nl, true);
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO plan;
    actual := sift_helpers.sorted_rows(q, '');
    RETURN actual = expected
       AND (node IS NULL OR jsonb_path_exists(plan, '$.**."Custom Plan Provider" ? (@ == $node)', jsonb_build_object('node', node)))
       AND (plan->0->'Plan'->>'Shared Hit Blocks')::int + (plan->0->'Plan'->>'Shared Read Blocks')::int < blocks;
END $$;

CREATE TABLE facts (ref_id int PRIMARY KEY, dim_a_id int, dim_b_id int, counter_a int, created_at bigint,
    value_num numeric(12,2), counter_b numeric(28,3));
INSERT INTO facts SELECT i, i % 49, i % 43, i % 17, i * 10, (i % 63) / 10.0,
    100000000000000000000 + (i % 63) / 10.0 FROM generate_series(1, 1536) i;
CREATE TABLE events (LIKE facts);
INSERT INTO events SELECT * FROM facts;
CREATE INDEX ON facts USING sift_col (ref_id, dim_a_id, dim_b_id, counter_a, created_at, value_num, counter_b);
VACUUM (FREEZE, ANALYZE) facts, events;

CREATE FUNCTION pg_temp.check_cte(table_name text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    q text := format('WITH facts_0 AS MATERIALIZED (SELECT count(*) AS counter_a FROM %I)', table_name);
BEGIN
    FOR i IN 1..21 LOOP
        q := q || format(', facts_%s AS MATERIALIZED (SELECT a.counter_a FROM facts_%s a CROSS JOIN facts_%s b WHERE a.counter_a = b.counter_a)', i, i - 1, i - 1);
    END LOOP;
    RETURN pg_temp.check_rows(q || ' SELECT counter_a FROM facts_21');
END $$;
SELECT pg_temp.check_cte('events') AS heap_cte;
SELECT pg_temp.check_cte('facts') AS indexed_cte;

CREATE TABLE dim_a (ref_id int, counter_a int, label text);
CREATE TABLE dim_b (LIKE dim_a);
INSERT INTO dim_a SELECT i, i % 7, repeat(md5(i::text), 5) FROM generate_series(1, 4096) i;
INSERT INTO dim_b SELECT i, i % 11, repeat(md5(i::text), 5) FROM generate_series(1, 4096) i;
ANALYZE dim_a, dim_b;
SET work_mem = '64kB';
SELECT pg_temp.check_rows(q) AND sift_helpers.plan_text(q) NOT LIKE '%Lookup Joins%' AS star_budget
FROM (VALUES ($q$SELECT a.label, b.label, count(*), sum(f.value_num)
    FROM facts f JOIN dim_a a ON f.dim_a_id = a.ref_id JOIN dim_b b ON f.dim_b_id = b.ref_id
    GROUP BY a.label, b.label$q$)) AS facts_join(q);
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_nestloop = off;
SELECT pg_temp.check_rows($q$SELECT f.ref_id, a.label FROM facts f JOIN dim_a a
    ON f.dim_a_id = a.ref_id$q$, 'Sift Hash Join') AS hash_join;
INSERT INTO dim_b SELECT 1, 0, md5(i::text) FROM generate_series(1, 2048) i;
ANALYZE dim_b;
SELECT pg_temp.check_rows($q$SELECT 1 FROM facts f JOIN dim_b d
    ON f.dim_b_id = d.ref_id LIMIT 17$q$, 'Sift Hash Join') AS hash_limit;
RESET enable_hashjoin;
RESET enable_mergejoin;
RESET enable_nestloop;
SET work_mem = '1MB';

TRUNCATE dim_a;
INSERT INTO dim_a SELECT i, i % 7, md5(i::text)
FROM (SELECT CASE WHEN i % 2 = 0 THEN i ELSE -i END AS i FROM generate_series(1, 4096) i) a;
ANALYZE dim_a;
SELECT pg_temp.check_rows($q$SELECT a.counter_a, count(*), sum(f.value_num)
    FROM facts f JOIN dim_a a ON f.dim_a_id = a.ref_id GROUP BY 1$q$, 'Sift Aggregate') AS star_widen;

CREATE TABLE orders (ref_id int, dim_a_id int, created_at bigint, label text) USING sift_table;
CREATE TABLE customers (LIKE orders) USING sift_table;
SELECT sift.table_set_option('orders', 'key_order', 'dim_a_id, created_at');
SELECT sift.table_set_option('customers', 'key_order', 'dim_a_id, created_at');
INSERT INTO orders SELECT ref_id, dim_a_id, created_at, NULL FROM facts WHERE ref_id % 16 = 15;
INSERT INTO customers SELECT ref_id, dim_a_id, created_at + 1, CASE WHEN ref_id % 7 <> 0 THEN md5(ref_id::text) END FROM facts;
VACUUM (FREEZE, ANALYZE) orders, customers;
SELECT pg_temp.check_cte('orders') AS table_cte;
SELECT pg_temp.check_rows($q$SELECT f.ref_id, d.label, d.ref_id FROM orders f LEFT JOIN LATERAL
    (SELECT label, ref_id FROM customers d WHERE d.dim_a_id = f.dim_a_id AND d.created_at <= f.created_at
    ORDER BY d.created_at DESC LIMIT 1) d ON true$q$, 'Sift As-Of Join', 300) AS asof_join;
SELECT pg_temp.check_rows($q$SELECT f.ref_id, d.label, d.ref_id FROM orders f LEFT JOIN LATERAL
    (SELECT label, ref_id FROM customers d WHERE d.dim_a_id = f.dim_a_id AND d.created_at >= f.created_at
    ORDER BY d.created_at LIMIT 1) d ON true$q$, 'Sift As-Of Join', 300) AS asof_forward;
SELECT pg_temp.check_rows($q$SELECT f.ref_id, d.label, d.ref_id FROM orders f LEFT JOIN LATERAL
    (SELECT label, ref_id FROM customers d WHERE d.dim_a_id = f.dim_a_id AND d.created_at >= f.created_at
    ORDER BY d.created_at LIMIT 1) d ON true WHERE f.ref_id < 0$q$) AS asof_empty;

CREATE TABLE docs (tenant_id int, category_id int, value_num numeric,
    counter_a int GENERATED ALWAYS AS (category_id + 1) STORED) PARTITION BY RANGE (tenant_id);
DO $$
BEGIN
    FOR i IN 0..11 LOOP
        EXECUTE format('CREATE TABLE docs_%s PARTITION OF docs FOR VALUES FROM (%s) TO (%s)', i, i, i + 1);
    END LOOP;
END $$;
CREATE TABLE docs_12 (category_id int, value_num numeric, tenant_id int,
    counter_a int GENERATED ALWAYS AS (category_id + 1) STORED);
ALTER TABLE docs ATTACH PARTITION docs_12 FOR VALUES FROM (12) TO (13);
INSERT INTO docs SELECT ref_id % 13, dim_a_id, value_num FROM facts;
CREATE INDEX ON docs USING sift_col (tenant_id, category_id, value_num, counter_a);
VACUUM (FREEZE, ANALYZE) docs;
SELECT pg_temp.check_rows($q$SELECT counter_a, count(*), sum(value_num)
    FROM docs WHERE tenant_id >= 2 AND tenant_id < 13 GROUP BY 1$q$, 'Sift Aggregate') AS partitioned;

SELECT pg_temp.check_rows(format($q$SELECT category_id, count(*), sum(counter_b)
    FROM (SELECT counter_a AS category_id, value_num, counter_b FROM facts) f
    WHERE value_num IN (%s, NULL) AND counter_b IN (%s)
        AND left(category_id::text, 1) <> '6' GROUP BY 1$q$,
    string_agg((i / 10.0)::text, ','), string_agg((100000000000000000000 + i / 10.0)::text, ','))
    , 'Sift Aggregate') AS numeric_filter
FROM generate_series(0, 22) i;

CREATE TABLE key_sets (ref_id int, category_id int);
INSERT INTO key_sets SELECT i % 53, i % 7 FROM generate_series(1, 640) i;
ANALYZE key_sets;
SET plan_cache_mode = force_generic_plan;
PREPARE facts_groups AS
SELECT d.category_id, count(*), sum(f.counter_b)
FROM key_sets d LEFT JOIN (
    SELECT ref_id, count(*) AS counter_b FROM facts GROUP BY ref_id
    UNION ALL
    SELECT ref_id, count(*) FROM facts WHERE ref_id <= 107 GROUP BY ref_id
) f ON repeat(d.ref_id::text, 256) = repeat(f.ref_id::text, 256)
GROUP BY d.category_id;
SELECT sift_helpers.plan_text('EXECUTE facts_groups') LIKE '%Sift Two-Level Aggregate%' AS spine_plan;
SET work_mem = '64kB';
CREATE FUNCTION pg_temp.check_spill() RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    plan jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) EXECUTE facts_groups' INTO plan;
    RETURN (plan->0->'Plan'->>'Temp Written Blocks')::int > 0;
END $$;
SELECT pg_temp.check_spill() AS spine_temp_blocks;
CREATE TEMP TABLE facts_result AS EXECUTE facts_groups;
DEALLOCATE facts_groups;
SET sift.enable_agg = off;
SELECT sift_helpers.sorted_rows($q$SELECT d.category_id, count(*), sum(f.counter_b)
    FROM key_sets d LEFT JOIN (
        SELECT ref_id, count(*) AS counter_b FROM facts GROUP BY ref_id
        UNION ALL
        SELECT ref_id, count(*) FROM facts WHERE ref_id <= 107 GROUP BY ref_id
    ) f ON repeat(d.ref_id::text, 256) = repeat(f.ref_id::text, 256)
    GROUP BY d.category_id$q$) = sift_helpers.sorted_rows('SELECT * FROM facts_result') AS spine_spill;
DROP TABLE key_sets, facts_result;

DROP TABLE facts, events, dim_a, dim_b, orders, customers, docs;
DROP EXTENSION pg_sift_helpers, pg_sift;
