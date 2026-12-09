\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET work_mem = '4MB';
SET statement_timeout = '4s';
SET random_page_cost = 1000;
SET seq_page_cost = 1000;

CREATE TABLE dim_a (ref_id int, tenant_id int, PRIMARY KEY (ref_id, tenant_id));
CREATE TABLE dim_b (parent_id int, tenant_id int, PRIMARY KEY (parent_id, tenant_id));
CREATE TABLE dim_c (parent_id int, ref_id int, PRIMARY KEY (parent_id, ref_id));
CREATE INDEX dim_a_key ON dim_a (tenant_id, ref_id);
CREATE INDEX dim_b_key ON dim_b (tenant_id, parent_id);
CREATE INDEX dim_c_member ON dim_c (ref_id, parent_id);
CREATE INDEX dim_a_col ON dim_a USING sift_col (ref_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX dim_b_col ON dim_b USING sift_col (parent_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX dim_c_col ON dim_c USING sift_col (ref_id, parent_id) WITH (track_changes = 'ctid');
INSERT INTO dim_a SELECT i % 64 + 1, i FROM generate_series(1, 4096) i;
INSERT INTO dim_b SELECT i % 32 + 1, i FROM generate_series(1, 4096) i;
INSERT INTO dim_c SELECT i % 32 + 1, i FROM generate_series(1, 64) i;

CREATE TABLE facts (id int, ref_id int, created_at timestamp, value_num int, deleted_at timestamp);
INSERT INTO facts SELECT i, i % 64 + 1, timestamp '2025-01-01' + i * interval '1 minute', i % 23, NULL
FROM generate_series(1, 2048) i;
CREATE INDEX facts_col ON facts USING sift_col (id, ref_id, created_at, value_num, deleted_at)
WITH (key_order = 'ref_id, created_at',
      scope = 'tenant_id: ref_id -> dim_a(ref_id, tenant_id) | dim_b(parent_id, tenant_id) via dim_c(parent_id, ref_id)');
VACUUM (FREEZE, ANALYZE) facts, dim_a, dim_b, dim_c;

CREATE TEMP TABLE key_sets (kind text, body text);
INSERT INTO key_sets VALUES
('aggregate', $$SELECT count(*), sum(value_num) FROM facts WHERE ref_id IN
    (SELECT ref_id FROM dim_a WHERE tenant_id = 34 UNION
     SELECT ref_id FROM dim_b JOIN dim_c USING (parent_id) WHERE tenant_id = 34)$$),
('top', $$SELECT id, created_at FROM facts WHERE deleted_at IS NULL AND ref_id IN
    (SELECT ref_id FROM dim_a WHERE tenant_id = 34 UNION
     SELECT ref_id FROM dim_b JOIN dim_c USING (parent_id) WHERE tenant_id = 34)
    ORDER BY created_at DESC LIMIT 6$$);

CREATE FUNCTION pg_temp.same(body text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE expected text;
BEGIN
    SET LOCAL sift.enable_agg = off;
    expected := sift_helpers.sorted_rows(body);
    SET LOCAL sift.enable_agg = on;
    RETURN expected = sift_helpers.sorted_rows(body);
END $$;

CREATE FUNCTION pg_temp.bounded(body text, source text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, FORMAT JSON) ' || body INTO plan;
    RETURN (plan->0->'Plan'->>'Shared Hit Blocks')::int + (plan->0->'Plan'->>'Shared Read Blocks')::int < 160
        AND (source IS NULL OR jsonb_path_exists(plan, '$.**."Scope Source" ? (@ == $source)', jsonb_build_object('source', source)));
END $$;

SELECT kind, pg_temp.same(body) AS matching,
       pg_temp.bounded(body, CASE kind WHEN 'top' THEN 'Stored Top-N' ELSE 'Stored summary' END) AS bounded
FROM key_sets ORDER BY kind;
UPDATE dim_a SET ref_id = 64 WHERE tenant_id = 34;
UPDATE dim_c SET parent_id = 3 WHERE ref_id = 64;
UPDATE dim_b SET parent_id = 4 WHERE tenant_id = 34;
INSERT INTO facts VALUES (2049, 64, '2025-02-01', 99, NULL);
SELECT sift.col_promote('facts_col') >= 0 AS promoted;
UPDATE facts SET deleted_at = '2025-02-01' WHERE id = 2049;
SELECT kind, pg_temp.same(body) AS matching,
       pg_temp.bounded(body, CASE kind WHEN 'aggregate' THEN 'Stored summary' END) AS bounded
FROM key_sets ORDER BY kind;
VACUUM facts;
SELECT kind, pg_temp.same(body) AS matching,
       pg_temp.bounded(body, CASE kind WHEN 'aggregate' THEN 'Stored summary' END) AS bounded
FROM key_sets ORDER BY kind;
REINDEX INDEX facts_col;
SELECT kind, pg_temp.same(body) AS matching,
       pg_temp.bounded(body, CASE kind WHEN 'top' THEN 'Stored Top-N' ELSE 'Stored summary' END) AS bounded
FROM key_sets ORDER BY kind;

DROP TABLE facts, dim_a, dim_b, dim_c;
CREATE TABLE dim_a (ref_id int, tenant_id int, PRIMARY KEY (ref_id, tenant_id));
CREATE INDEX dim_a_key ON dim_a (tenant_id, ref_id);
CREATE INDEX dim_a_col ON dim_a USING sift_col (ref_id, tenant_id) WITH (track_changes = 'ctid');
INSERT INTO dim_a VALUES (1, 1), (1, 2), (2, 1);
CREATE TABLE facts (ref_id int, value_num int);
INSERT INTO facts SELECT i % 3 + 1, i FROM generate_series(1, 256) i;
CREATE INDEX facts_col ON facts USING sift_col (ref_id, value_num)
WITH (key_order = 'ref_id', rollup_columns = 'off', scope = 'tenant_id: ref_id -> dim_a(ref_id, tenant_id)');
VACUUM (FREEZE, ANALYZE) facts, dim_a;
SET enable_memoize = off;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
\set scan 'SELECT count(*), sum(value_num) FROM facts JOIN dim_a USING (ref_id) WHERE tenant_id IN (1, 2) AND value_num < 250'
SELECT pg_temp.same(:'scan') AS matching, pg_temp.bounded(:'scan', 'Member scan') AS bounded;
DROP TABLE facts, dim_a;
DROP EXTENSION pg_sift_helpers, pg_sift;
