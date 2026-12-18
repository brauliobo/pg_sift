SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SET max_parallel_maintenance_workers = 0;
SET jit = off;
CREATE TABLE events (id bigint PRIMARY KEY, item_id bigint, day date, category int, scores jsonb, padding text)
    WITH (autovacuum_enabled = false);
CREATE INDEX events_col ON events USING sift_col (id, item_id, day, category, scores, padding)
    WITH (key_order = 'item_id, day', paths = 'scores.* float8', preagg = 'off', track_changes = 'id');
SELECT sift._test_f2_split_many('events_col', 1, NULL, :parts - 1, 1000) \g /dev/null
INSERT INTO events SELECT p * 10000 + i, p * 1000 + (i - 1) / 128 + 1, DATE '2025-01-01' + i % 100,
    i % 8, jsonb_build_object('m1', i % 10, 'm2', i % 9, 'm3', i % 7, 'm4', i % 8),
    (SELECT string_agg(md5((i * 100 + k)::text), '') FROM generate_series(1, 4) k)
FROM generate_series(0, :parts - 1) p CROSS JOIN generate_series(1, 2048) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) events;
SELECT sift._test_f2_stage_flush('events_col') \g /dev/null
SELECT sift._test_f2_slab_flush('events_col', part_id, key_lo)
FROM sift._test_f2_partitions('events_col') WHERE has_slab \g /dev/null
SELECT sift._test_f2_compact('events_col', p.part_id, p.key_lo,
    ARRAY(SELECT part_gen FROM sift._test_f2_parts('events_col', p.part_id, p.key_lo) WHERE level = 0))
FROM sift._test_f2_partitions('events_col') p WHERE l0_parts > 0 \g /dev/null
SET maintenance_work_mem = '256kB';
CREATE INDEX totals ON events USING sift_preagg (item_id, date_trunc('month', day::timestamp), category)
    WITH (granularity = 'granule', unnest = 'scores.*',
          measures = 'avg(value), count(distinct id), count(distinct item_id), buckets(value, 6.0, 8.0), per_fact',
          refresh = 'manual');
RESET maintenance_work_mem;
