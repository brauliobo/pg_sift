\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET TimeZone = 'UTC';

CREATE TABLE grp (item_id int, grp_id int, PRIMARY KEY (item_id, grp_id));
CREATE INDEX grp_journal ON grp USING sift_col (item_id, grp_id) WITH (track_changes = 'ctid');
CREATE TABLE fact (id int PRIMARY KEY, item_id int, ts date, score int, meta jsonb);
INSERT INTO grp SELECT i, 1 + i % 2 FROM generate_series(1, 12) i;
INSERT INTO fact
SELECT i, 1 + i % 12, DATE '2025-01-01' + i % 85, i,
       jsonb_build_object('k1', (i % 25 - 12) + 0.25, 'm' || lpad((i % 32)::text, 2, '0'), i % 13 + 0.5)
       || CASE WHEN i % 3 <> 0 THEN jsonb_build_object('k2', i % 15 + 0.5) ELSE '{}'::jsonb END
       || CASE WHEN i = 1 THEN '{"a0":1.25}'::jsonb ELSE '{}'::jsonb END
FROM generate_series(1, 3600) i;
ANALYZE fact, grp;

CREATE FUNCTION check_scope(q text, source text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE p text; plan text := ''; a text; b text;
BEGIN
    SET LOCAL sift.enable_agg = on;
    FOR p IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
        plan := plan || p;
    END LOOP;
    EXECUTE 'SELECT string_agg(x::text, ''|'' ORDER BY x::text) FROM (' || q || ') x' INTO a;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'SELECT string_agg(x::text, ''|'' ORDER BY x::text) FROM (' || q || ') x' INTO b;
    RETURN a IS NOT DISTINCT FROM b AND CASE source
        WHEN 'stored' THEN plan LIKE '%Custom Scan (Sift Scope Summary)%Scope Source: Stored summary%'
        WHEN 'overlay' THEN plan LIKE '%Scope Source: Stored summary%Summary Coverage: Corrected with changes%'
        WHEN 'join' THEN plan LIKE '%Custom Scan (Sift Scope Summary)%Scope Source: Join%'
        ELSE plan NOT LIKE '%Custom Scan (Sift Scope Summary)%' END;
END $$;

\set aggs 'avg((meta->>''k1'')::float8), sum((meta->>''k1'')::float8), min((meta->>''k1'')::float8), max((meta->>''k1'')::float8), count((meta->>''k1'')::float8), sum((meta->>''k2'')::float8), count((meta->>''k2'')::float8), sum(score)'
\set from ' FROM fact JOIN grp USING (item_id) WHERE grp_id = 1'
\set whole 'SELECT ' :aggs :from
\set monthly 'SELECT date_trunc(''month'', ts), ' :aggs :from ' GROUP BY 1'
CREATE INDEX fact_scope ON fact USING sift_col (id, item_id, ts, score, meta)
WITH (key_order = 'item_id, ts', paths = 'meta.* float8',
      scope = 'grp_id: item_id -> grp(item_id, grp_id)', track_changes = 'ctid');
SELECT check_scope(:'whole', 'stored') AS explicit_whole, check_scope(:'monthly', 'stored') AS explicit_monthly;
SELECT check_scope('SELECT sum((meta->>''a0'')::float8)' || :'from', 'scan') AS rare_key;

INSERT INTO fact VALUES (3601, 2, '2025-02-02', 5, '{"k1":2.25,"k2":3.5}');
DELETE FROM fact WHERE id = 1;
SELECT check_scope(:'whole', 'overlay') AS added_and_deleted;
UPDATE grp SET grp_id = 1 WHERE item_id = 3;
SELECT check_scope(:'whole', 'overlay') AS pair_edit;
INSERT INTO fact SELECT i, 2, DATE '2025-02-02', 5, '{"a0":0.5}'::jsonb FROM generate_series(4001, 4300) i;
SELECT sift._test_f2_scope_refresh('fact_scope') = 1 AS refreshed;
SELECT sift._test_f2_scope_info('fact_scope', 0) ~ 'refreshes=0/0/0 combined=1 ' AS incremental;
SELECT check_scope(:'whole', 'stored') AS refreshed_whole, check_scope(:'monthly', 'stored') AS refreshed_monthly;
SELECT check_scope('SELECT sum((meta->>''a0'')::float8)' || :'from', 'scan') AS bindings_preserved;
DROP INDEX fact_scope;

CREATE INDEX fact_scope ON fact USING sift_col (id, item_id, ts, score, meta)
WITH (key_order = 'item_id, ts', paths = 'auto',
      scope = 'grp_id: item_id -> grp(item_id, grp_id)', track_changes = 'ctid');
SELECT 'paths=auto: meta.* float8' = ANY(reloptions) AS inferred_wildcard FROM pg_class WHERE oid = 'fact_scope'::regclass;
SELECT check_scope(:'whole', 'stored') AS auto_whole, check_scope(:'monthly', 'stored') AS auto_monthly;
SELECT check_scope('SELECT sum((meta->>''a0'')::float8)' || :'from', 'stored') AS rebuilt_bindings;

INSERT INTO fact VALUES (3602, 2, '2025-02-03', 5, '{"k1":"-4.25","k2":7.5}');
SELECT check_scope(:'whole', 'join') AS slab_exception;
VACUUM fact;
SELECT check_scope(:'whole', 'join') AS part_exception;
SELECT check_scope('SELECT sum(score)' || :'from', 'stored') AS plain_measure;

DROP INDEX fact_scope;
DELETE FROM fact WHERE id = 3602;
CREATE INDEX fact_scope ON fact USING sift_col (id, item_id, ts, score, meta)
WITH (key_order = 'item_id, ts', paths = 'meta.* float8', preagg = 'off',
      scope = 'grp_id: item_id -> grp(item_id, grp_id)', track_changes = 'ctid');
SELECT check_scope(:'whole', 'stored') AS dictionary_discovery;

DROP INDEX fact_scope;
CREATE INDEX fact_scope ON fact USING sift_col (id, item_id, ts, score, meta)
WITH (key_order = 'item_id, ts', paths = 'meta.* float4',
      scope = 'grp_id: item_id -> grp(item_id, grp_id)', track_changes = 'ctid');
SELECT check_scope('SELECT avg((meta->>''k1'')::real), count((meta->>''k1'')::real)' || :'from', 'stored') AS float4_map;

DROP FUNCTION check_scope(text, text);
DROP TABLE fact, grp;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
