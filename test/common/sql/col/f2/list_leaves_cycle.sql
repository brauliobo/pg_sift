-- one part of :n granules of 128 rows; per-fact list states at part grain; delete, update and reinsert rows of two granules
CREATE TABLE events(id int PRIMARY KEY, entity int NOT NULL, doc jsonb NOT NULL);
INSERT INTO events
SELECT i, (i - 1) / 128, CASE
    WHEN i % 17 = 0 THEN '{"items": []}'
    WHEN i % 19 = 0 THEN '{"items": [{"tag": "t1", "code": "a", "flag": "x", "score": null}]}'
    ELSE jsonb_build_object('items', jsonb_build_array(
        jsonb_build_object('tag', 't' || i % 5, 'code', 'a', 'flag', 'x', 'score', i % 10),
        jsonb_build_object('tag', 't' || i % 5, 'code', 'a', 'flag', 'y', 'score', i % 7),
        jsonb_build_object('tag', 't' || i % 3, 'code', 'b', 'flag', 'y', 'score', 5 + i % 4))) END::jsonb
FROM generate_series(1, 128 * :n) i;
VACUUM (FREEZE, ANALYZE) events;
CREATE INDEX events_col ON events USING sift_col(entity, id, doc)
    WITH (key_order = 'entity, id', preagg = 'off',
          paths = 'doc.items[]{tag astext, code astext, flag astext, score float8}');
CREATE INDEX event_totals ON events USING sift_preagg(entity)
    WITH (unnest = 'doc.items', dims = 'tag, code', element_enum = 'flag',
          measures = 'avg(score), count(score), buckets(score, 6, 8), per_fact',
          granularity = 'part', refresh = 'manual');
SELECT :n || ' source', count(*) = 1, sum(granules) = :n FROM sift.parts('events_col');
SELECT :n || ' clean', pg_temp.derived_same(:'q'), (pg_temp.derived_plan(:'q') #>> '{Sift,Granules,Scanned}')::int = 0;
DELETE FROM events WHERE id = 3;
UPDATE events SET doc = '{"items": [{"tag": "t2", "code": "a", "flag": "x", "score": 9}]}' WHERE id = 128 * :n - 1;
-- Settle DV without FREEZE folding the GROUP_REPLACE col_delta into a new base part_gen before the lag check.
VACUUM (ANALYZE) events;
SELECT :n || ' lag', pg_temp.derived_same(:'q'), (pg_temp.derived_plan(:'q') #>> '{Sift,Granules,Scanned}')::int <= least(:n, 2) + 1;
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT sift.maintain('event_totals') \g /dev/null
SELECT :n || ' refresh', base_granules_decoded <= least(:n, 2) + 1 FROM sift._test_f2_preagg_refresh_stats();
SELECT :n || ' current', pg_temp.derived_same(:'q'), pg_temp.derived_clean('event_totals');
INSERT INTO events VALUES (3, 0, '{"items": [{"tag": "t3", "code": "a", "flag": "y", "score": 2}, {"tag": "t3", "code": "a", "flag": "x", "score": 4}]}');
DELETE FROM events WHERE id = 5;
SELECT :n || ' pending', pg_temp.derived_same(:'q');
VACUUM (ANALYZE) events;
SELECT :n || ' reinsert lag', pg_temp.derived_same(:'q'), (pg_temp.derived_plan(:'q') #>> '{Sift,Granules,Scanned}')::int <= 3;
SELECT sift.maintain('event_totals') \g /dev/null
SELECT :n || ' reinsert current', pg_temp.derived_same(:'q'), pg_temp.derived_clean('event_totals');
DROP TABLE events;
