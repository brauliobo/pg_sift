-- IN lists retain the element type and skip NULLs when planning a bounded expression.
-- requires: build col
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
CREATE TABLE in_types AS
SELECT i AS id, k::int2 AS s, k AS n, k::int8 AS b, date '2020-01-01' + k AS d,
       timestamp '2020-01-01' + k * interval '1 day' AS ts,
       timestamptz '2020-01-01 UTC' + k * interval '24 hours' AS tz, k::text AS t
FROM generate_series(1, 20000) i, LATERAL (SELECT i % 7 AS k) v;
CREATE INDEX ON in_types USING sift_col (id, s, n, b, d, ts, tz, t);
VACUUM (FREEZE, ANALYZE) in_types;
DO $$
DECLARE predicate text; ids int[]; item record;
BEGIN
  PERFORM set_config('sift.enable_agg', 'on', true), set_config('sift.agg_force', 'on', true);
  FOREACH predicate IN ARRAY ARRAY[
    's IN (1::int2, NULL, 3::int2)', 'n IN (1, NULL, 3)', 'b IN (1::int8, NULL, 3::int8)',
    $q$d IN (date '2020-01-02', NULL, date '2020-01-04')$q$,
    $q$ts IN (timestamp '2020-01-02', NULL, timestamp '2020-01-04')$q$,
    $q$tz IN (timestamptz '2020-01-02 UTC', NULL, timestamptz '2020-01-04 UTC')$q$,
    $q$t IN ('1', NULL, '3')$q$
  ] LOOP
    ids := '{}';
    FOR item IN EXECUTE format('SELECT id, b + 1 FROM in_types WHERE %s ORDER BY id LIMIT 5', predicate) LOOP
      ids := array_append(ids, item.id);
    END LOOP;
    IF ids IS DISTINCT FROM ARRAY[1,3,8,10,15] THEN RAISE EXCEPTION 'wrong result for %: %', predicate, ids; END IF;
  END LOOP;
END $$;
DROP TABLE in_types;
DROP EXTENSION pg_sift;
