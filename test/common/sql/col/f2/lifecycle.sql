SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=128,l0_slab_flush_rows=256';
SET jit = off;
CREATE TABLE entities (entity_id int PRIMARY KEY);
INSERT INTO entities SELECT generate_series(0, 127);
CREATE TABLE dim_pairs (entity_id int, grp int, PRIMARY KEY(entity_id, grp));
INSERT INTO dim_pairs SELECT entity_id, (entity_id + j) % 32 FROM entities, generate_series(0, 3) j;
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, v int, tag int, day date DEFAULT date '2024-01-01') WITH (parallel_workers = 2, fillfactor = 70);
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, v, tag, day)
    WITH (key_order = 'id', track_changes = 'id', preagg = 'off');
SELECT sift._test_f2_split_many('facts_col', 1, NULL, 3, 4096) \g /dev/null
INSERT INTO facts SELECT i + p * 4096, i % 128, i, i % 8, date '2024-01-01' + i % 31
FROM generate_series(0, 2047) i, generate_series(0, 3) p ORDER BY i, p;
SELECT sift._test_f2_slab_flush('facts_col', part_id, key_lo) FROM sift._test_f2_partitions('facts_col') \g /dev/null
ANALYZE facts;
SELECT pg_temp.require(count(*) = 4 AND min(total_rows) = 2048 AND
    array_agg(key_lo ORDER BY part_id) = ARRAY[NULL,4096,8192,12288]::bigint[], 'four ranges')
FROM sift._test_f2_partitions('facts_col') \g /dev/null
SELECT pg_temp.require(bool_and(id / 4096 = (n - 1) % 4), 'interleaved heap')
FROM (SELECT id, row_number() OVER (ORDER BY ctid) n FROM facts) r \g /dev/null

CREATE PROCEDURE pg_temp.exercise_tiers() LANGUAGE plpgsql AS $$
DECLARE p jsonb;
BEGIN
    PERFORM sift._test_f2_compact('facts_col', 1, NULL,
        ARRAY(SELECT part_gen FROM sift.parts('facts_col') WHERE part_id = 1));
    INSERT INTO facts VALUES (2048, 0, 0, 0);
    COMMIT;
    PERFORM sift._test_f2_slab_flush('facts_col', 1, NULL);
    UPDATE facts SET v = -v WHERE id = 12289;
    COMMIT;
    PERFORM pg_temp.require((SELECT count(DISTINCT level) = 3 FROM sift.parts('facts_col')
        WHERE kind = 'immutable' AND level BETWEEN 0 AND 2), 'immutable levels');
    PERFORM pg_temp.require((SELECT sum(nblocks) > 0 FROM sift.col_extents('facts_col')
        WHERE what = 'col_delta'), 'column delta');
    SET LOCAL max_parallel_workers_per_gather = 2;
    SET LOCAL min_parallel_table_scan_size = 0;
    SET LOCAL parallel_setup_cost = 0;
    SET LOCAL parallel_tuple_cost = 0;
    SET LOCAL work_mem = '64kB';
    p := pg_temp.work_plan('SELECT id, v FROM facts ORDER BY v, id');
    PERFORM pg_temp.require((p->'Plan'->>'Temp Written Blocks')::bigint > 0, 'spill');
    PERFORM pg_temp.require(EXISTS (SELECT FROM pg_temp.derived_nodes(p->'Plan') n
        WHERE (n->>'Workers Launched')::int > 0), 'workers launched');
END $$;
