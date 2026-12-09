\pset format unaligned
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;

CREATE TABLE grp (k1 int, k2 int, PRIMARY KEY (k1, k2));
CREATE TABLE fact (k1 int, id int, meta jsonb) WITH (autovacuum_enabled = false);
INSERT INTO grp VALUES (1, 1), (2, 1);
INSERT INTO fact
SELECT 1 + i % 2, i, CASE i % 16
    WHEN 0 THEN NULL WHEN 1 THEN '{}'::jsonb
    WHEN 2 THEN '{"score":null,"n2":null,"n4":null,"n8":null}'::jsonb
    ELSE jsonb_build_object('score', (i % 19 - 9) * 0.25, 'n2', i % 27 - 13,
                            'n4', 100000 + i, 'n8', 9000000000000000000 - i) END
FROM generate_series(1, 2000) i;

CREATE FUNCTION check_query(q text, marker text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE p text; a text; b text; used boolean := marker IS NULL;
BEGIN
    FOR p IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
        used := used OR coalesce(p ~ marker, false);
    END LOOP;
    EXECUTE 'SELECT string_agg(x::text, ''|'' ORDER BY x::text) FROM (' || q || ') x' INTO a;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'SELECT string_agg(x::text, ''|'' ORDER BY x::text) FROM (' || q || ') x' INTO b;
    PERFORM set_config('sift.enable_agg', 'on', true);
    RETURN used AND a IS NOT DISTINCT FROM b;
END $$;

CREATE FUNCTION check_measures(expr text, lane text, marker text, kinds text[] DEFAULT ARRAY['count','sum','avg','min','max'])
RETURNS boolean LANGUAGE sql AS $$
    SELECT check_query('SELECT ' || string_agg(kind || '(' || expr || ')', ', ') || ' FROM fact f ' || lane, marker)
    FROM unnest(kinds) kind
$$;

CREATE INDEX fact_idx ON fact USING sift_col (k1, id, meta)
WITH (key_order = 'k1, id', paths = 'meta.score float4, meta.n2 int2, meta.n4 int4, meta.n8 int8',
      preagg = 'cube(k1: meta.score, meta.n2, meta.n4, meta.n8)',
      scope = 'k2: k1 -> grp(k1, k2)', track_changes = 'ctid');
VACUUM (ANALYZE) fact, grp;
\set scope 'JOIN grp g ON g.k1 = f.k1 WHERE g.k2 = 1'
\set row 'WHERE f.k1 <= 2'
\set summary 'Scope Source: Stored summary'
\set cube '[1-9][0-9]* answered from stored aggregates'
\set score '(meta->>\'score\')::real'
\set extrema '{count,min,max}'
SET sift.agg_exact_float = off;
SELECT check_measures(:'score', :'scope', :'summary') AS scope_float4,
       check_measures(:'score', :'row', :'cube') AS cube_float4;
SET sift.agg_exact_float = on;
SELECT check_measures(:'score', :'scope', :'summary', :'extrema') AS scope_float4,
       check_measures(:'score', :'row', :'cube', :'extrema') AS cube_float4,
       check_measures(:'score', :'scope', NULL) AS exact_float4;
SELECT key, check_measures(format('(meta->>%L)::numeric', key), :'scope', :'summary') AS scope_numeric,
            check_measures(format('(meta->>%L)::numeric', key), :'row', :'cube') AS cube_numeric
FROM unnest(ARRAY['n2','n4','n8']) key ORDER BY key;
SELECT CASE WHEN current_setting('server_version_num')::int < 180000 THEN true
            ELSE check_measures('(meta->''n8'')::numeric', :'row', :'cube') END AS jsonb_numeric,
       CASE WHEN current_setting('server_version_num')::int < 180000 THEN true
            ELSE check_measures('(meta->''score'')::real', :'scope', :'summary', :'extrema') END AS jsonb_float4;

INSERT INTO fact VALUES (1, 2001, '{"score":"NaN","n2":1.5,"n4":1.5,"n8":1.5}'),
                        (2, 2002, '{"score":"Infinity"}');
VACUUM fact;
SET sift.agg_exact_float = off;
SELECT check_measures(:'score', :'scope', 'Scope Source: Join') AS scope_exception,
       check_measures(:'score', :'row', 'Granules: [1-9][0-9]* scanned') AS cube_exception;
SELECT key, check_measures(format('(meta->>%L)::numeric', key), :'scope', 'Scope Source: Join') AS scope_exception,
            check_measures(format('(meta->>%L)::numeric', key), :'row', 'Aggregate Source: PostgreSQL') AS cube_exception
FROM unnest(ARRAY['n2','n4','n8']) key ORDER BY key;
SELECT check_query($q$
    SELECT f.k1, sum((f.meta->>'n2')::numeric) + 1 AS total FROM fact f GROUP BY 1
    HAVING min((f.meta->>'n2')::numeric) < 0
$q$, 'Aggregate Source: PostgreSQL') AS grouped_exception;

DROP INDEX fact_idx;
DELETE FROM fact WHERE id > 2000;
CREATE INDEX fact_map ON fact USING sift_col (k1, id, meta)
WITH (key_order = 'k1, id', paths = 'meta.* float4', preagg = 'rollup(meta.*)', track_changes = 'ctid');
VACUUM fact;
SELECT check_measures(:'score', :'row', :'cube') AS map_float4;
SET sift.agg_exact_float = on;
SELECT check_measures(:'score', :'row', :'cube', :'extrema') AS map_float4;
INSERT INTO fact VALUES (1, 2001, '{"score":"-Infinity"}'), (2, 2002, '{"score":"NaN"}');
VACUUM fact;
SELECT check_measures(:'score', :'row', 'Granules: [1-9][0-9]* scanned') AS map_exception,
       check_measures(:'score', 'WHERE f.k1 = 1', NULL) AS map_infinity;

DROP FUNCTION check_measures(text, text, text, text[]);
DROP FUNCTION check_query(text, text);
DROP TABLE fact, grp;
