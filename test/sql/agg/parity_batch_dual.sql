\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=1024';
SET sift.agg_exact_float = off;
SET jit = off;
SET work_mem = '512kB';
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 1000;

CREATE TABLE facts (id int, tenant_id int, category_id bigint, set_id bigint,
                    label text, value_txt text, counter_a int, counter_b float8, value_num numeric);
INSERT INTO facts
SELECT i, nullif(i % 613, 0), i % 11, CASE WHEN i % 613 <> 1 THEN i % 19 END,
       CASE WHEN i % 13 <> 0 THEN repeat(chr(97 + i % 21), 90) || i % 43 END,
       CASE WHEN i % 7 <> 0 THEN repeat(chr(97 + i % 9), 1 + i % 110) END,
       CASE WHEN i % 613 <> 1 THEN nullif(i % 17, 0) END,
       CASE WHEN i % 613 <> 1 THEN nullif(i % 17, 0) * 0.25 END, round((i % 9)::numeric, i % 5)
FROM generate_series(1, 6120) i;
CREATE INDEX facts_col ON facts USING sift_col
    (id, tenant_id, category_id, set_id, label, value_txt, counter_a, counter_b, value_num);
VACUUM (FREEZE, ANALYZE) facts;

CREATE FUNCTION pg_temp.matching(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE want text;
BEGIN
    SET LOCAL sift.enable_agg = off;
    want := sift_helpers.sorted_rows(q);
    SET LOCAL sift.enable_agg = on;
    RETURN sift_helpers.sorted_rows(q) IS NOT DISTINCT FROM want;
END $$;

SELECT name, sift_helpers.plan_pushed(sift_helpers.plan_text(q)) AS pushed, pg_temp.matching(q) AS matching
FROM (VALUES
    ('wide keys', 'SELECT tenant_id, category_id, set_id, count(*) FROM facts GROUP BY 1, 2, 3'),
    ('text keys', 'SELECT label, count(*) FROM facts GROUP BY 1'),
    ('text state growth', 'SELECT value_txt, string_agg(value_txt, '','') FROM facts GROUP BY 1'),
    ('integer state', 'SELECT tenant_id, count(DISTINCT counter_a) FROM facts GROUP BY 1'),
    ('string states', 'SELECT set_id, min(value_txt), max(value_txt), string_agg(value_txt, '','' ORDER BY id) FROM facts GROUP BY 1'),
    ('integer and floating states', 'SELECT tenant_id, sum(set_id), sum(counter_b), min(counter_a), max(counter_b) FROM facts GROUP BY 1'),
    ('numeric and text distinct', 'SELECT tenant_id, count(DISTINCT value_num), count(DISTINCT value_txt) FROM facts GROUP BY 1'),
    ('numeric row distinct', 'SELECT count(DISTINCT (value_num, counter_a)) FROM facts'),
    ('filtered and generic states', 'SELECT tenant_id, sum(counter_b) FILTER (WHERE counter_a > 8), bit_or(counter_a / (counter_a - 8)) FILTER (WHERE counter_a > 8) FROM facts GROUP BY 1')
) AS cases(name, q)
ORDER BY name;

SELECT pg_temp.matching('SELECT sum(counter_b) FILTER (WHERE counter_a > 8), avg(counter_b) FILTER (WHERE counter_a > 8) FROM facts') AS matching;

SET max_parallel_workers_per_gather = 4;
SET sift.test_agg_par_min_rows = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET work_mem = '1536kB';
SELECT pg_temp.matching('SELECT tenant_id, sum(set_id), sum(counter_b), min(counter_a), max(counter_b) FROM facts GROUP BY 1') AS matching;
SELECT pg_temp.matching('SELECT label, count(DISTINCT value_txt) FROM facts GROUP BY 1') AS matching;
SELECT pg_temp.matching('SELECT count(DISTINCT label) FROM facts') AS matching;
SELECT sift_helpers.plan_text('SELECT count(DISTINCT label) FROM facts', true) ~ '32 hash partitions' AS partition_budget;
SELECT count(*) = 0 AS temp_files_closed FROM pg_ls_tmpdir();

DROP TABLE facts;
DROP EXTENSION pg_sift_helpers, pg_sift;
