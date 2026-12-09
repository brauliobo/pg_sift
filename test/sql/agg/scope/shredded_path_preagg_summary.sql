SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET TimeZone = 'UTC';
CREATE TABLE grp (item_id int, grp_id int, PRIMARY KEY (item_id, grp_id)) WITH (autovacuum_enabled = false);
CREATE TABLE fact (id bigserial, item_id int, ts date, val int, meta jsonb) WITH (autovacuum_enabled = false);
INSERT INTO grp SELECT i, 1 + i % 2 FROM generate_series(1, 12) i;
INSERT INTO fact (item_id, ts, val, meta)
SELECT i, DATE '2025-01-01' + j % 85, j,
       CASE j % 11 WHEN 0 THEN NULL WHEN 1 THEN '{}'::jsonb
       WHEN 2 THEN '{"score":null,"k":null}'::jsonb
       ELSE jsonb_build_object('score', (j % 17 - 8) * 0.25, 'k', (j % 13 - 6) * 0.5, 'n', j % 13 - 6) END
FROM generate_series(1, 12) i CROSS JOIN generate_series(1, 520) j;
CREATE INDEX fact_scope ON fact USING sift_col (id, item_id, ts, val, meta)
WITH (key_order = 'item_id, ts', paths = 'meta.score float8, meta.n int4', preagg = 'cube(item_id: meta.score, meta.n)',
      scope = 'grp_id: item_id -> grp(item_id, grp_id)', track_changes = 'ctid');
VACUUM (ANALYZE) fact, grp;
SET sift.agg_force = on;

CREATE FUNCTION check_query(q text, marker text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE p text; a text; b text; used boolean := false;
BEGIN
    FOR p IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
        used := used OR p ~ marker;
    END LOOP;
    EXECUTE 'SELECT string_agg(x::text, ''|'' ORDER BY x::text) FROM (' || q || ') x' INTO a;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'SELECT string_agg(x::text, ''|'' ORDER BY x::text) FROM (' || q || ') x' INTO b;
    PERFORM set_config('sift.enable_agg', 'on', true);
    RETURN used AND a IS NOT DISTINCT FROM b;
END $$;

SELECT check_query($q$
    SELECT date_trunc('month', f.ts), count(*), count((f.meta->>'score')::float8),
           avg((f.meta->>'score')::float8), sum((f.meta->>'score')::float8),
           min((f.meta->>'score')::float8), max((f.meta->>'score')::float8)
    FROM fact f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 GROUP BY 1
$q$, 'Scope Source: Stored summary') AS monthly;
SELECT check_query($q$
    SELECT count(*), avg((f.meta->>'n')::int4), sum((f.meta->>'n')::int4)
    FROM fact f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 1
$q$, 'Scope Source: Stored summary') AS all_time;
SELECT check_query($q$
    SELECT item_id, count(*), avg((meta->>'score')::float8), sum((meta->>'n')::int4)
    FROM fact WHERE item_id <= 10 GROUP BY 1
$q$, '[1-9][0-9]* answered from stored aggregates') AS row_cube;
DELETE FROM fact WHERE item_id = 2 AND val = 8;
UPDATE fact SET meta = '{"score":"-2.75","k":"-3.5","n":"4"}' WHERE item_id = 2 AND val = 9;
VACUUM fact;
SELECT check_query($q$
    SELECT date_trunc('month', f.ts), count(*), avg((f.meta->>'score')::float8)
    FROM fact f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 GROUP BY 1
$q$, 'Scope Source: Join') AS changed_scope;
SELECT check_query($q$
    SELECT item_id, count(*), avg((meta->>'score')::float8), sum((meta->>'n')::int4)
    FROM fact WHERE item_id <= 10 GROUP BY 1
$q$, 'Granules: [1-9][0-9]* scanned') AS changed_row_cube;
DROP INDEX fact_scope;
UPDATE fact SET meta = '{"score":-2.75,"k":-3.5,"n":4}' WHERE item_id = 2 AND val = 9;
CREATE INDEX fact_map ON fact USING sift_col (id, item_id, ts, val, meta)
WITH (key_order = 'item_id, ts', paths = 'meta.* float8', preagg = 'rollup(meta.*)', track_changes = 'ctid');
VACUUM fact;
SELECT check_query($q$
    SELECT count(*), count((meta->>'k')::float8), avg((meta->>'k')::float8) FROM fact WHERE item_id <= 10
$q$, '[1-9][0-9]* answered from stored aggregates') AS map_cube;
SELECT check_query($q$
    SELECT count(*), avg((meta->>'missing')::float8) FROM fact WHERE item_id <= 10
$q$, '[1-9][0-9]* answered from stored aggregates') AS absent_key;


DELETE FROM fact WHERE item_id = 2 AND val = 10;
UPDATE fact SET meta = '{"k":"-3.25"}' WHERE item_id = 2 AND val = 9;
VACUUM fact;
SELECT check_query($q$
    SELECT count(*), avg((meta->>'k')::float8) FROM fact WHERE item_id <= 10
$q$, 'Granules: [1-9][0-9]* scanned') AS changed_map_cube;

\set VERBOSITY terse
UPDATE fact SET meta = '{"k":"invalid"}' WHERE item_id = 2 AND val = 9;
VACUUM fact;
SELECT avg((meta->>'k')::float8) FROM fact WHERE item_id <= 10;
SET sift.enable_agg = off;
SELECT avg((meta->>'k')::float8) FROM fact WHERE item_id <= 10;
RESET sift.enable_agg;

DROP FUNCTION check_query(text, text);
DROP TABLE fact, grp;
