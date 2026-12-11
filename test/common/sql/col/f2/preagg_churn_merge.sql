SELECT format('SET sift.test_limits = %L', 'f2_granule_rows=64,l0_slab_flush_rows=' || (:n / 2)) \gexec
CREATE TABLE events (id int, label uuid, amount int);
CREATE INDEX events_col ON events USING sift_col (id, label, amount) WITH (key_order = 'id', preagg = 'off');
INSERT INTO events SELECT i, md5((i % :keys)::text)::uuid, i % 7 FROM generate_series(1, :n / 2) i;
SELECT sift._test_f2_slab_flush('events_col', 1, NULL) \g /dev/null
INSERT INTO events SELECT i, md5((2 + i % :keys)::text)::uuid, i % 7 FROM generate_series(:n / 2 + 1, :n) i;
SELECT sift._test_f2_slab_flush('events_col', 1, NULL) \g /dev/null
SELECT count(*) AS l1_parts FROM sift._test_f2_parts('events_col', 1, NULL) WHERE level = 1;
SELECT sift.stats_reset() \g /dev/null
CREATE INDEX events_summary ON events USING sift_preagg (label) INCLUDE (amount) WITH (granularity = 'global');
SELECT :n AS rows,
       max(value) FILTER (WHERE name = 'global_rollup_inputs') AS merge_inputs,
       max(value) FILTER (WHERE name = 'preagg_dict_merge_values') AS values_merged,
       max(value) FILTER (WHERE name = 'preagg_dict_sort_values') - 2 * :keys AS values_resorted
FROM sift.stats(local => true);
SELECT sift.stats_reset() \g /dev/null
SELECT done, rows_in, rows_out
FROM sift._test_f2_compact('events_col', 1, NULL,
    ARRAY(SELECT part_gen FROM sift._test_f2_parts('events_col', 1, NULL) WHERE level = 1 ORDER BY part_gen));
SELECT NOT busy AS refreshed FROM sift.maintain('events_summary');
SELECT (jsonb_path_query_first(pg_temp.derived_plan(:'merge_query'), '$.**."Global Rollups Used"') #>> '{}')::int AS global_rollups,
       pg_temp.churn_parity(:'merge_query') AS parity;
DELETE FROM events WHERE id = 7;
UPDATE events SET amount = 23 WHERE id = 129;
INSERT INTO events VALUES (:n + 1, md5('1')::uuid, 42);
VACUUM (FREEZE, ANALYZE) events;
SELECT NOT busy AS refreshed FROM sift.maintain('events_summary');
SELECT pg_temp.churn_parity(:'merge_query') AS mixed_dml_parity;
SELECT pg_temp.derived_clean('events_summary') AS clean;
DROP TABLE events;
