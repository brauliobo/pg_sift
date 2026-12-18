\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift;
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;
SET timezone = 'Asia/Kathmandu';

CREATE TABLE calendar_facts (id int PRIMARY KEY, happened date, metrics jsonb, items jsonb);
INSERT INTO calendar_facts
SELECT i, CASE WHEN i % 13 <> 0 THEN DATE '1999-10-01' + i % 366 END,
  jsonb_build_object('score', i % 10),
  jsonb_build_array(jsonb_build_object('kind', 'event_' || i % 2, 'score', i % 10))
FROM generate_series(1, 6000) i;
VACUUM (FREEZE, ANALYZE) calendar_facts;

CREATE FUNCTION pg_temp.calendar_check(q text, show_source bool) RETURNS text
LANGUAGE plpgsql SET sift.enable_agg = on AS $$
DECLARE
  plan jsonb := pg_temp.derived_plan(q);
  used bool;
  same bool;
BEGIN
  used := jsonb_path_exists(plan, '$.** ? (@."Pre-Aggregated Granules" > 0 || @."Answered From Stored Aggregates" > 0)');
  EXECUTE 'CREATE TEMP TABLE calendar_actual ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE calendar_expected ON COMMIT DROP AS ' || q;
  SELECT NOT EXISTS ((TABLE calendar_actual EXCEPT ALL TABLE calendar_expected)
                     UNION ALL (TABLE calendar_expected EXCEPT ALL TABLE calendar_actual)) INTO same;
  DROP TABLE calendar_actual, calendar_expected;
  RETURN CASE WHEN NOT same THEN 'differs' WHEN NOT show_source THEN 'same' WHEN used THEN 'stored' ELSE 'raw' END;
END $$;

CREATE FUNCTION pg_temp.calendar_cases(show_source bool) RETURNS TABLE (label text, answer text) LANGUAGE sql AS $body$
SELECT concat_ws(' ', lane, mode, unit), pg_temp.calendar_check(format(template, bucket, filter), show_source)
FROM (VALUES
  ('map', $q$SELECT %1$s AS bucket, e.key, count(*), round(avg(e.value::float8)::numeric, 8)
    FROM calendar_facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) e WHERE %2$s GROUP BY 1,2$q$),
  ('list', $q$SELECT bucket, kind, count(DISTINCT id) AS facts, round(avg(score)::numeric, 8), count(*) FILTER (WHERE score >= 8) AS high FROM (
    SELECT f.id, %1$s AS bucket, i.kind, avg(i.score) AS score
    FROM calendar_facts f CROSS JOIN LATERAL jsonb_to_recordset(f.items) i(kind text, score float8)
    WHERE %2$s GROUP BY 1,2,3) inner_groups GROUP BY 1,2$q$)
) lanes(lane, template)
CROSS JOIN (VALUES ('quarter'), ('year')) units(unit)
CROSS JOIN LATERAL (VALUES
  ('all', format('date_trunc(%L, happened)::date', unit), 'true'),
  ('aligned', format('(date_trunc(%L, happened::timestamp)::date + interval ''1 year'')::date', unit),
    $$happened >= DATE '1999-12-01' AND happened < DATE '2000-04-01'$$),
  ('straddle', format('date_trunc(%L, happened)::date', unit),
    $$happened >= DATE '1999-12-15' AND happened < DATE '2000-04-01'$$)
) cases(mode, bucket, filter)
ORDER BY lane, mode, unit
$body$;

CREATE INDEX calendar_base ON calendar_facts USING sift_col (id, happened, metrics, items)
  WITH (key_order = 'id, happened', preagg = 'rollup(metrics.*)',
        paths = 'metrics.* float8, items[]{kind astext, score float8}',
        buckets = 'metrics.*: [6, 8]; items[].score: [6, 8]');
SELECT 'legacy month', * FROM pg_temp.calendar_cases(true);
DROP INDEX calendar_base;

CREATE INDEX calendar_base ON calendar_facts USING sift_col (id, happened, metrics, items)
  WITH (preagg = 'off', paths = 'metrics.* float8, items[]{kind astext, score float8}');
CREATE INDEX calendar_map ON calendar_facts USING sift_preagg (date_trunc('month', happened::timestamp))
  WITH (unnest = 'metrics.*', measures = 'avg(value)', granularity = 'granule');
CREATE INDEX calendar_list ON calendar_facts USING sift_preagg (date_trunc('month', happened::timestamp))
  WITH (unnest = 'items[]', dims = 'kind', measures = 'avg(score), buckets(score, 6, 8), per_fact', granularity = 'granule');
SELECT 'date month', * FROM pg_temp.calendar_cases(true);
INSERT INTO calendar_facts VALUES (6001, DATE '2000-02-29', '{"score":8}', '[{"kind":"event_1","score":8}]');
SELECT 'date month with uncovered tail', * FROM pg_temp.calendar_cases(false);

DROP TABLE calendar_facts;
DROP EXTENSION pg_sift;
