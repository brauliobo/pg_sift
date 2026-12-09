\pset format unaligned
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;

CREATE FUNCTION check_cube(q text, hit boolean DEFAULT true) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE p text; a text; b text; used boolean := false; scanned boolean := false;
BEGIN
    FOR p IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
        used := used OR p ~ '[1-9][0-9]* answered from stored aggregates';
        scanned := scanned OR p ~ 'Granules: [1-9][0-9]* scanned';
    END LOOP;
    EXECUTE 'SELECT string_agg(x::text, ''|'' ORDER BY x::text) FROM (' || q || ') x' INTO a;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'SELECT string_agg(x::text, ''|'' ORDER BY x::text) FROM (' || q || ') x' INTO b;
    PERFORM set_config('sift.enable_agg', 'on', true);
    RETURN used = hit AND (hit OR scanned) AND a IS NOT DISTINCT FROM b;
END $$;

CREATE TABLE fact (id int, meta jsonb);
INSERT INTO fact
SELECT i, CASE i % 11 WHEN 0 THEN NULL WHEN 1 THEN '{}'::jsonb
          WHEN 2 THEN '{"b":null,"n":null,"t":null}'::jsonb
          ELSE jsonb_build_object('b', i % 2 = 0, 'n', i % 3, 't', chr(97 + i % 5)) END
FROM generate_series(1, 4000) i;
CREATE INDEX fact_paths ON fact USING sift_col (id, meta)
WITH (paths = 'meta.b bool, meta.n int4, meta.t text',
      preagg = 'cube(meta.b, meta.n, meta.t; distinct(meta.b, meta.n, meta.t))');
VACUUM (ANALYZE) fact;

SELECT path, check_cube(format('SELECT count(%1$s), count(DISTINCT %1$s) FROM fact', expr)) AS counts,
       check_cube(format('SELECT %1$s, count(*) FROM fact GROUP BY 1', expr)) AS groups,
       check_cube(format('SELECT count(*) FROM fact WHERE %s = %s', expr, val)) AS filtered
FROM (VALUES ('bool', '(meta->>''b'')::bool', 'true'),
             ('int', '(meta->>''n'')::int4', '1'),
             ('text', 'meta->>''t''', '''c''')) AS p(path, expr, val) ORDER BY path;

SELECT check_cube($q$SELECT (meta->>'b')::bool, (meta->>'n')::int4, count(*) FROM fact
                    GROUP BY 1, 2$q$) AS joint_paths;

DROP INDEX fact_paths;
UPDATE fact SET meta = '{"b":"true","n":"1","t":2}' WHERE id = 3;
CREATE INDEX fact_paths ON fact USING sift_col (id, meta)
WITH (paths = 'meta.b bool, meta.n int4, meta.t text',
      preagg = 'cube(meta.b, meta.n, meta.t; distinct(meta.b, meta.n, meta.t))');
VACUUM fact;
SELECT check_cube('SELECT count((meta->>''b'')::bool), count(DISTINCT (meta->>''n'')::int4) FROM fact', false) AS mixed_counts,
       check_cube('SELECT meta->>''t'', count(*) FROM fact GROUP BY 1', false) AS mixed_groups,
       check_cube('SELECT count(*) FROM fact WHERE meta->>''t'' = ''2''', false) AS mixed_text,
       check_cube('SELECT count(*) FROM fact WHERE (meta->>''n'')::int4 = 1', false) AS mixed_int,
       check_cube('SELECT count(*) FROM fact WHERE (meta->>''b'')::bool', false) AS mixed_bool;
DROP INDEX fact_paths;
UPDATE fact SET meta = '{"n":"invalid"}' WHERE id = 3;
CREATE INDEX fact_paths ON fact USING sift_col (id, meta) WITH (paths = 'meta.n int4', preagg = 'cube(meta.n)');
VACUUM fact;
\set VERBOSITY sqlstate
SELECT count(*) FROM fact WHERE (meta->>'n')::int4 = 1;
SET sift.enable_agg = off;
SELECT count(*) FROM fact WHERE (meta->>'n')::int4 = 1;
RESET sift.enable_agg;
\set VERBOSITY default
DROP TABLE fact;

CREATE TABLE fact (id int, grp_id int, deleted_at timestamp, meta jsonb);
INSERT INTO fact
SELECT i, CASE WHEN i % 7 <> 0 THEN i % 5 END,
       CASE WHEN i % 100 = 0 THEN TIMESTAMP '2025-01-01' + i * INTERVAL '1 second' END,
       CASE WHEN i % 5 = 4 THEN '{}'::jsonb
            WHEN i % 13 = 0 THEN NULL
            WHEN i % 11 = 0 THEN '{"k1":null}'::jsonb
            WHEN i % 3 = 0 THEN jsonb_build_object('k1', i % 8)
            ELSE jsonb_build_object('k1', i % 8, 'k2', i % 16) END
FROM generate_series(1, 4000) i;
CREATE INDEX fact_map ON fact USING sift_col (id, grp_id, deleted_at, meta)
WITH (paths = 'meta.* float8', preagg = 'cube(deleted_at); rollup(meta.*)');
VACUUM (ANALYZE) fact;
SELECT check_cube($q$SELECT avg((meta->>'k1')::float8), avg((meta->>'k2')::float8),
                            count(*), count((meta->>'missing')::float8) FROM fact$q$) AS multi_key,
       check_cube($q$SELECT avg((meta->>'k1')::float8), count(*) FROM fact WHERE deleted_at IS NULL$q$) AS filtered_map;
DROP INDEX fact_map;
ALTER TABLE fact DROP COLUMN deleted_at;
CREATE INDEX fact_map ON fact USING sift_col (id, grp_id, meta)
WITH (paths = 'meta.* float8', preagg = 'cube(grp_id); rollup(meta.*)');
VACUUM fact;
SELECT check_cube($q$SELECT grp_id, min((meta->>'k1')::float8), max((meta->>'k2')::float8), count(*)
                    FROM fact GROUP BY 1$q$) AS grouped_map,
       check_cube($q$SELECT grp_id, avg((meta->>'missing')::float8), count(*) FROM fact
                    WHERE grp_id >= 3 GROUP BY 1$q$) AS filtered_groups;

DROP TABLE fact;
DROP FUNCTION check_cube(text, boolean);

SET plan_cache_mode = force_generic_plan;

CREATE TABLE facts (counter_a int, set_id int, metrics jsonb);
INSERT INTO facts
SELECT i, i % 2, jsonb_build_object('value_num', i % 5) FROM generate_series(1, 80) i;
CREATE INDEX facts_metrics ON facts USING sift_col (counter_a, set_id, metrics)
WITH (key_order = 'set_id', paths = 'metrics.* float8');
VACUUM (ANALYZE) facts;

PREPARE path_avg(int) AS
    SELECT avg((metrics->>'value_num')::float8) FROM facts WHERE set_id = $1;
EXECUTE path_avg(0);
UPDATE facts SET metrics = '{"value_num":1e300}' WHERE counter_a = 1;

\set VERBOSITY sqlstate
EXECUTE path_avg(1);
EXECUTE path_avg(0);
VACUUM (ANALYZE) facts;
EXECUTE path_avg(1);
SELECT avg((metrics->>'value_num')::float8) FROM facts WHERE counter_a = 1;
SET sift.agg_exact_float = on;
EXECUTE path_avg(1);
SET sift.enable_agg = off;
EXECUTE path_avg(1);

SET sift.enable_agg = on;
SET sift.agg_exact_float = off;
UPDATE facts SET metrics = '{"value_num":"invalid"}' WHERE counter_a = 1;
VACUUM (ANALYZE) facts;
EXECUTE path_avg(0);
EXECUTE path_avg(1);

DEALLOCATE path_avg;
DROP TABLE facts;

-- Parallel Gather over shredded float8 path avg (table_set_option paths) and 22003/PG fallback
CREATE TABLE facts_par (id int NOT NULL, grp int NOT NULL, metrics jsonb NOT NULL)
    USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('facts_par', 'paths', 'metrics.v float8');
INSERT INTO facts_par
SELECT i, i % 4, jsonb_build_object('v', (i % 10)::float8)
FROM generate_series(1, 512) i;
VACUUM (ANALYZE) facts_par;

SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET sift.test_agg_par_min_rows = 0;

EXPLAIN (COSTS OFF)
SELECT grp, avg((metrics->>'v')::float8) FROM facts_par GROUP BY grp ORDER BY grp;

CREATE FUNCTION check_par_avg(q text, OUT parallel_sift bool, OUT workers_ok bool, OUT pg_src bool)
    LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO j;
    parallel_sift := coalesce(jsonb_path_query_first(j, '$.**."Custom Plan Provider"') #>> '{}', '') = 'Sift Aggregate'
                     AND coalesce((jsonb_path_query_first(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")."Parallel Aware"') #>> '{}')::bool, false);
    workers_ok := coalesce((jsonb_path_query_first(j, '$.**."Workers Launched"') #>> '{}')::int, 0) >= 1;
    pg_src := coalesce(jsonb_path_query_first(j, '$.**."Aggregate Source"') #>> '{}', '') = 'PostgreSQL';
END $$;

SELECT (check_par_avg('SELECT grp, avg((metrics->>''v'')::float8) FROM facts_par GROUP BY grp')).*;
SELECT (check_par_avg('SELECT grp, avg((metrics->>''v'')::float8) FROM facts_par GROUP BY grp ORDER BY 2 DESC LIMIT 2')).*;

PREPARE par_path_avg(int) AS
    SELECT count(*), avg((metrics->>'v')::float8) FROM facts_par WHERE grp = $1;
SELECT (check_par_avg('EXECUTE par_path_avg(0)')).*;

UPDATE facts_par SET metrics = '{"v":1e300}' WHERE id = 1;
EXECUTE par_path_avg(1);
EXECUTE par_path_avg(0);
SELECT (check_par_avg('EXECUTE par_path_avg(0)')).*;

DELETE FROM facts_par WHERE grp = 1 AND id <> 1;
SELECT (check_par_avg('EXECUTE par_path_avg(1)')).*;
SELECT (check_par_avg('SELECT grp, avg((metrics->>''v'')::float8) FROM facts_par GROUP BY grp ORDER BY 2 DESC LIMIT 2')).*;
EXECUTE par_path_avg(1);

DEALLOCATE par_path_avg;
DROP FUNCTION check_par_avg(text);
DROP TABLE facts_par;
RESET sift.test_agg_par_min_rows;
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
RESET max_parallel_workers_per_gather;
RESET plan_cache_mode;
RESET sift.agg_force;
