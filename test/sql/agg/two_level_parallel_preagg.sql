\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=256';
SET max_parallel_workers_per_gather = 3;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';

CREATE TABLE events (
  id bigint PRIMARY KEY, entity_id bigint, token int, event_date date, doc jsonb
);
INSERT INTO events
SELECT g, 1 + g % 4, g % 61, date '2025-01-01' + g % 120,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('kind', 'high', 'score', 4 + 3 * (g / 61 % 3)),
         jsonb_build_object('kind', 'low', 'score', 4 + 3 * (g / 61 % 3))))
FROM generate_series(1, 8192) g;
VACUUM (FREEZE, ANALYZE) events;
CREATE INDEX events_col ON events USING sift_col (id, entity_id, token, event_date, doc)
WITH (key_order = 'entity_id, event_date',
      paths = 'doc.items[]{kind astext, score float8}',
      buckets = 'doc.items[].score: [6.0, 8.0]');

CREATE FUNCTION pg_temp.check_rollup(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  oracle jsonb;
  answer jsonb;
  plan jsonb;
  node jsonb;
BEGIN
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'SELECT jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)) FROM (' || q || ') t' INTO oracle;
  SET LOCAL sift.enable_agg = on;
  FOR parallel_mode IN 0..1 LOOP
    PERFORM set_config('sift.parallel_scan', CASE parallel_mode WHEN 0 THEN 'off' ELSE 'on' END, true);
    EXECUTE 'SELECT jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)) FROM (' || q || ') t' INTO answer;
    IF answer IS DISTINCT FROM oracle OR answer IS NULL THEN
      RAISE EXCEPTION 'result mismatch with parallel mode %', parallel_mode;
    END IF;
    IF current_setting('sift.test_create_format1') = 'off' THEN
      EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
      node := jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
      IF coalesce((node->>'Pre-Aggregated Granules')::int, 0) < 8 THEN
        RAISE EXCEPTION 'rollup did not use enough pre-aggregated granules: %', plan;
      END IF;
    END IF;
  END LOOP;
  RETURN 'ok';
END $$;

SELECT $q$
WITH periods(period, rng, iv) AS (
  VALUES ('current', daterange('2025-03-01', '2025-05-01'), interval '0 months'),
         ('prior', daterange('2025-01-01', '2025-03-01'), interval '2 months'),
         ('empty', daterange('2024-01-01', '2024-02-01'), interval '0 months')
),
all_dates AS (
  SELECT period, generate_series(date_trunc('month', lower(rng))::date + iv,
    date_trunc('month', upper(rng) - 1)::date + iv, interval '1 month')::date AS month
  FROM periods
),
mapped AS (
  SELECT f.id, f.entity_id, f.token, p.period,
         (date_trunc('month', f.event_date)::date + p.iv)::date AS month,
         avg(e.score) AS score, count(f.id) FILTER (WHERE e.kind = 'high') AS high_count
  FROM events f JOIN periods p ON f.event_date <@ p.rng
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS e(kind text, score float8)
  WHERE f.event_date BETWEEN '2025-01-01' AND '2025-04-30' AND e.score IS NOT NULL
  GROUP BY f.id, f.entity_id, f.token, p.period, (date_trunc('month', f.event_date)::date + p.iv)::date
)
SELECT d.period, d.month, round(avg(m.score)::numeric, 6),
       sum(m.high_count), count(DISTINCT m.id), count(DISTINCT m.entity_id), count(DISTINCT m.token),
       count(DISTINCT m.token) FILTER (WHERE m.score >= 8.0),
       count(DISTINCT m.token) FILTER (WHERE m.score < 6.0)
FROM all_dates d
LEFT JOIN mapped m ON m.period = d.period AND m.month = d.month
GROUP BY d.period, d.month
$q$ AS rollup \gset
SELECT pg_temp.check_rollup(:'rollup');
SELECT pg_temp.check_rollup(replace(replace(:'rollup', ' + p.iv', ''), ' + iv', ''));

DROP TABLE events;
DROP EXTENSION pg_sift_test;
