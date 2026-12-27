-- A member of a map read next to the unnest of an array (col/f2/agg/unnest/member.c): the leaves of a map hold floats or text, and the scan reads a float leaf as float8, so a cast of
-- the member's jsonb to an integer, a float4 or a float8 is the cast of that number, and a map of integers or a text member keeps the normal plan. Every statement runs with the
-- scan and without it: `scan` or `plain`, then whether the rows are the same.
SET client_min_messages = warning;
SELECT current_setting('server_version_num')::int >= 180000 AS jsonb_null_casts_to_null;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
SET sift.agg_force = on;

CREATE TABLE mc (id int PRIMARY KEY, tags text[], f8 jsonb, f4 jsonb, i4 jsonb, tx jsonb) WITH (autovacuum_enabled = false);
INSERT INTO mc SELECT i, ARRAY['x' || i % 3, 'y' || i % 2],
	CASE WHEN i % 17 = 0 THEN NULL ELSE jsonb_build_object('a', (i % 5) + 0.5, 'b', i % 9) END,
	jsonb_build_object('a', (i % 5) + 0.25),
	jsonb_build_object('k', i % 7),
	jsonb_build_object('s', (i % 4)::text)
FROM generate_series(1, 6000) i;
CREATE INDEX mc_col ON mc USING sift_col (id, tags, f8, f4, i4, tx) WITH (paths = 'tags[] text, f8.* float8, f4.* float4, i4.* int4, tx.* text');
VACUUM (FREEZE, ANALYZE) mc;

CREATE FUNCTION mc_outcome(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a jsonb; b jsonb; j jsonb;
BEGIN
	PERFORM set_config(s, 'off', true) FROM unnest(ARRAY['enable_seqscan', 'enable_indexscan', 'enable_bitmapscan', 'enable_indexonlyscan']) s;
	EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO a;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO b;
	PERFORM set_config('sift.enable_agg', 'on', true);
	RETURN (CASE WHEN jsonb_path_exists(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")') THEN 'scan' ELSE 'plain' END) || ' ' ||
		(CASE WHEN a IS NOT DISTINCT FROM b THEN 'same' ELSE 'DIFFERENT' END);
END $$;

CREATE TABLE shapes (n int, label text, q text);
INSERT INTO shapes VALUES
  (1, 'float8 cast',      $q$SELECT e, sum((t.f8 -> 'a')::float8), count((t.f8 -> 'b')::float8) FROM mc t, LATERAL unnest(t.tags) AS e GROUP BY e$q$),
  (2, 'int4 cast',        $q$SELECT e, sum((t.f8 -> 'a')::int4) FROM mc t, LATERAL unnest(t.tags) AS e GROUP BY e$q$),
  (3, 'int8 cast',        $q$SELECT e, sum((t.f8 -> 'a')::int8) FROM mc t, LATERAL unnest(t.tags) AS e GROUP BY e$q$),
  (4, 'int2 cast',        $q$SELECT e, max((t.f8 -> 'b')::int2) FROM mc t, LATERAL unnest(t.tags) AS e GROUP BY e$q$),
  (5, 'float4 leaf',      $q$SELECT e, sum((t.f4 -> 'a')::float4) FROM mc t, LATERAL unnest(t.tags) AS e GROUP BY e$q$),
  (6, 'float4 minimum',   $q$SELECT e, min((t.f4 -> 'a')::float4) FROM mc t, LATERAL unnest(t.tags) AS e GROUP BY e$q$),
  (7, 'cast in a filter', $q$SELECT e, count(*) FILTER (WHERE (t.f8 -> 'b')::int4 > 4) FROM mc t, LATERAL unnest(t.tags) AS e GROUP BY e$q$),
  (8, 'integer map',      $q$SELECT e, sum((t.i4 -> 'k')::int4) FROM mc t, LATERAL unnest(t.tags) AS e GROUP BY e$q$),
  (9, 'text member',      $q$SELECT e, count((t.tx ->> 's')::int4) FROM mc t, LATERAL unnest(t.tags) AS e GROUP BY e$q$);

SELECT n, label, mc_outcome(q) AS outcome FROM shapes ORDER BY n;

DROP TABLE shapes, mc;
DROP FUNCTION mc_outcome(text);
RESET sift.agg_force;
