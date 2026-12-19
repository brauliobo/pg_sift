\ir map_batches.sql
CREATE INDEX events_pa ON events USING sift_preagg(entity, date_trunc('month', day::timestamp), grp, region)
    WITH (unnest = 'scores.*', granularity = 'granule', refresh = 'manual',
          measures = 'avg(value), count(value), count(distinct id), count(distinct entity), buckets(value, 6, 8)');
SELECT set_config('cube.codes', :'regions', false) \g /dev/null
SELECT pg_temp.cube_case('all', 'true');
SELECT pg_temp.cube_case('member', 'entity IN (2, 5, 9)');
SELECT pg_temp.cube_case('code', $$region = 'AB'$$);
SELECT pg_temp.cube_case('window', $$day BETWEEN DATE '2025-01-01' AND DATE '2025-01-03'$$);
SELECT pg_temp.cube_case('bucket', 'true', $$SELECT grp, m.key, count(DISTINCT id) FILTER (WHERE m.value::float8 < 6), count(DISTINCT id)
    FROM events CROSS JOIN LATERAL jsonb_each_text(scores) m$$);
UPDATE events SET scores = CASE id % 3 WHEN 0 THEN '{}' WHEN 1 THEN NULL ELSE '{"a":null,"b":6}' END::jsonb WHERE id % 512 = 1;
SELECT pg_temp.cube_case('live', 'true');
SELECT 'clean', pg_temp.derived_clean('events_pa');
DROP TABLE events;
