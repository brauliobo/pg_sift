CREATE TABLE samples (id bigint PRIMARY KEY, entity_id bigint, day date, grp int, ratings jsonb, padding text)
    WITH (autovacuum_enabled = false);
CREATE INDEX samples_col ON samples USING sift_col (id, entity_id, day, grp, ratings, padding)
    WITH (key_order = 'entity_id, day', paths = 'ratings.* float8', preagg = 'off', track_changes = 'id');
SELECT sift._test_f2_split_many('samples_col', 1, NULL, 3, 1000) \g /dev/null
INSERT INTO samples SELECT p * 10000 + i, p * 1000 + (i - 1) / 128 + 1, DATE '2025-01-01' + i % 100,
    i % 8, jsonb_build_object('m1', i % 10, 'm2', i % 9, 'm3', i % 7, 'm4', i % 8),
    (SELECT string_agg(md5((i * 100 + k)::text), '') FROM generate_series(1, :pad) k)
FROM generate_series(0, 3) p CROSS JOIN generate_series(1, 2048) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) samples;
SELECT sift._test_f2_stage_flush('samples_col') \g /dev/null
SELECT sift._test_f2_slab_flush('samples_col', part_id, key_lo)
FROM sift._test_f2_partitions('samples_col') WHERE has_slab \g /dev/null
SELECT sift._test_f2_compact('samples_col', p.part_id, p.key_lo,
    ARRAY(SELECT part_gen FROM sift._test_f2_parts('samples_col', p.part_id, p.key_lo) WHERE level = 0))
FROM sift._test_f2_partitions('samples_col') p WHERE l0_parts > 0 \g /dev/null
SET maintenance_work_mem = '256kB';
CREATE INDEX totals ON samples USING sift_preagg (entity_id, grp)
    WITH (granularity = 'granule', unnest = 'ratings.*', measures = 'count(value), sum(value)', refresh = 'manual');
RESET maintenance_work_mem;
UPDATE samples SET ratings = '{"m1":7,"m2":9}' WHERE id % 10000 = 256;
VACUUM (FREEZE, ANALYZE) samples;
SET max_parallel_maintenance_workers = 2;
SET sift.vacuum_rewrite_limit = 1;
SELECT sift.stats_reset() \g /dev/null
INSERT INTO claims SELECT :pad, more, NOT busy, (SELECT sum(bytes) FROM sift.parts('samples_col') WHERE level > 0)
FROM pg_temp.step('totals', 10, 0);
UPDATE claims SET parts = (SELECT value FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') / 128,
    dead = (SELECT sum(dead_rows) FROM sift.parts('samples_col') WHERE level > 0)
WHERE pad = :pad;
RESET max_parallel_maintenance_workers;
RESET sift.vacuum_rewrite_limit;
SELECT sift.maintain('totals') \g /dev/null
SELECT 'parity ' || :'pad', pg_temp.parity();
SELECT 'integrity ' || :'pad', count(*) = 0 FROM sift.check('totals', true);
DROP TABLE samples;
