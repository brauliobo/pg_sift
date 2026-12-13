\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE points (id int, k int) WITH (autovacuum_enabled = off);
CREATE INDEX points_i ON points USING sift_col(k sift.col_int4_ops, id sift.col_int4_ops) WITH (key_order = 'k, id');
CREATE PROCEDURE add_points() LANGUAGE plpgsql AS $$
BEGIN
    FOR j IN 0..15 LOOP
        INSERT INTO points SELECT i + j * 1024, i % 47 FROM generate_series(1,1024) i;
        COMMIT;
        PERFORM sift._test_f2_slab_flush('points_i', part_id, key_lo) FROM sift._test_f2_partitions('points_i') WHERE has_slab;
        COMMIT;
    END LOOP;
END $$;
CALL add_points();
ANALYZE points;
SET work_mem = '64kB';
SET enable_seqscan = off;
SET enable_sort = off;
SET sift.enable_agg = off;
DO $$
DECLARE j jsonb;
BEGIN
    EXECUTE 'EXPLAIN (COSTS OFF, FORMAT JSON) SELECT id FROM points ORDER BY k, id' INTO j;
    IF j::text NOT LIKE '%points_i%' OR j::text LIKE '%"Sort"%' THEN RAISE EXCEPTION 'missing ordered scan'; END IF;
END $$;
SELECT array_agg(id) AS ids FROM (SELECT id FROM points ORDER BY k, id) p \gset
SELECT :'ids'::int[] = array_agg(i ORDER BY ((i-1)%1024+1)%47, i) AS ordered FROM generate_series(1,16384) i;
SELECT array_agg(id) AS rev FROM (SELECT id FROM points ORDER BY k DESC, id DESC) p \gset
SELECT :'rev'::int[] = array_agg(i ORDER BY ((i-1)%1024+1)%47 DESC, i DESC) AS reverse_order FROM generate_series(1,16384) i;
SELECT array_agg(i % 4096) AS vals FROM generate_series(1,16384) i \gset
SELECT count(*) = 4095 AS exact FROM points WHERE id = ANY(:'vals'::int[]) AND k = ANY(:'vals'::int[]);
CREATE TABLE labels (v text COLLATE "C");
INSERT INTO labels SELECT i::text FROM generate_series(1,10000) i;
CREATE INDEX labels_col ON labels USING sift_col(v);
VACUUM ANALYZE labels;
SELECT count(*) = 12 AS matches FROM labels WHERE v IN ('1','2','3','4','5','6','7','8','9','10','11','12');
DROP TABLE labels;
DROP PROCEDURE add_points();
DROP TABLE points;
SELECT count(*) = 4 AND bool_and(backend_visits > 0) AS visited FROM sift._test_phases()
WHERE phase_id = 'col.scan.ordered' AND unit = 'count' AND resource_id IN ('order_inputs.visits', 'sort_row.visits', 'ord_cur_sort.visits', 'sort_begin.visits');
SELECT count(*) = 5 AND bool_and(backend_visits > 0) AS visited FROM sift._test_phases()
WHERE phase_id = 'col.pred.membership' AND unit = 'count' AND resource_id IN ('pred_hash_fill.visits', 'pred_set_build.visits', 'pred_i64_set.visits', 'pred_sets_alloc.visits', 'unique_ints.visits');
DROP EXTENSION pg_sift_test, pg_sift;
