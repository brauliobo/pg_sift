\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET work_mem = '64kB';
SET sift.test_create_format1 = on;
CREATE TABLE entries (id int, label text);
INSERT INTO entries SELECT (i * 37) % 6000 + 1, md5(i::text) FROM generate_series(1, 6000) i;
CREATE UNIQUE INDEX entry_search ON entries USING sift (label) WITH (write_buffer_limit = 512);
DO $$ DECLARE held bigint; BEGIN
    FOR k IN 1..96 LOOP
        INSERT INTO entries VALUES (6000 + k, md5((6000 + k)::text))
        RETURNING (SELECT sum(total_bytes) FROM pg_backend_memory_contexts
                   WHERE name IN ('sift unique segments', 'sift unique reader')) INTO STRICT held;
        IF held IS NULL OR held > 65536 THEN
            RAISE EXCEPTION 'unique readers held % bytes', held;
        END IF;
        PERFORM sift.promote('entry_search');
    END LOOP;
END $$;
SELECT count(*) > 1 AS many_runs FROM sift.segments('entry_search') WHERE kind = 'immutable';
DO $$ BEGIN
    FOR k IN 1..6008 BY 601 LOOP
        BEGIN
            INSERT INTO entries VALUES (0, md5(k::text));
            RAISE EXCEPTION 'missing conflict';
        EXCEPTION WHEN unique_violation THEN NULL;
        END;
    END LOOP;
END $$;
CREATE TABLE numbers AS SELECT i AS id, (i * 17) % 36001 AS k FROM generate_series(1, 36000) i;
CREATE INDEX entry_order ON numbers USING sift_col (k, id)
    WITH (count_columns = 'off', order_array_columns = 'k', order_layout = 'compact');
VACUUM ANALYZE numbers;
SET sift.enable_col_scan = on;
SET max_parallel_workers_per_gather = 0;
SET enable_bitmapscan = off;
SET enable_seqscan = off;
SET enable_sort = off;
SET sift.enable_agg = off;
SELECT array_agg(k) = ARRAY(SELECT generate_series(36000, 1, -1)) AS ordered
FROM (SELECT k FROM numbers ORDER BY k DESC) s;
RESET enable_seqscan;
RESET enable_sort;
RESET sift.enable_agg;
SELECT phase_id, resource_id, (backend_visits > 0) = (resource_id <> 'seen_generations.visits') AS expected_path
FROM sift._test_phases()
WHERE unit = 'count' AND ((phase_id = 'bm25.unique.probe' AND resource_id IN ('candidates.visits', 'seen_generations.visits'))
    OR (phase_id = 'col.ordered.spill' AND resource_id = 'ord_spill.visits')) ORDER BY 1, 2;
DROP TABLE entries, numbers;
SET sift.test_create_format1 = off;
CREATE TABLE items (id int, label text);
CREATE UNIQUE INDEX item_key ON items USING sift_col (id);
DO $$ BEGIN
    FOR k IN 1..1500 LOOP
        INSERT INTO items VALUES (k, md5((k % 31)::text));
        COMMIT;
    END LOOP;
END $$;
\c -
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.backend_cache_kb = 256;
INSERT INTO items VALUES (1501, 'new');
DO $$ DECLARE k int; BEGIN
    FOREACH k IN ARRAY ARRAY[1, 677, 1499] LOOP
        BEGIN
            INSERT INTO items VALUES (k, 'duplicate');
            RAISE EXCEPTION 'missing conflict';
        EXCEPTION WHEN unique_violation THEN NULL;
        END;
    END LOOP;
END $$;
CREATE TABLE labels (label text, tag text, PRIMARY KEY (label, tag));
INSERT INTO labels SELECT md5(i::text), 'group' FROM generate_series(0, 30) i;
CREATE INDEX label_journal ON labels USING sift_col (label, tag) WITH (track_changes = 'ctid');
ALTER TABLE items SET (parallel_workers = 2);
SET min_parallel_table_scan_size = 0;
SET max_parallel_maintenance_workers = 2;
CREATE INDEX item_scope ON items USING sift_col (id, label)
    WITH (scope = 'tag: label -> labels(label, tag)', track_changes = 'ctid');
DO $$ BEGIN
    FOR k IN 1..13 LOOP
        INSERT INTO labels VALUES (md5(k::text), 'extra' || k);
        REINDEX INDEX item_scope;
    END LOOP;
END $$;
VACUUM ANALYZE items, labels;
SET sift.backend_cache_kb = 0;
SET sift.agg_force = on;
INSERT INTO labels VALUES (md5('1'), 'changed');
SELECT count(*) = 1549 AS joined FROM items i JOIN labels l USING (label) WHERE l.tag IN ('group', 'changed');
SELECT count(*) = 0 AS verified FROM sift.check('item_scope', true);
SELECT count(*) = 0 AS no_retained_runs FROM pg_backend_memory_contexts WHERE name = 'sift cache scope key store run';
SELECT phase_id, resource_id, backend_visits > 0 AS visited FROM sift._test_phases()
WHERE unit = 'count' AND ((phase_id = 'col.keystore.lookup' AND resource_id IN
    ('refresh_runs.visits', 'merge_runs.visits', 'merge_current.visits', 'kview_put.visits', 'keystore_word_codes.visits'))
    OR (phase_id = 'col.dictionary.decode' AND resource_id IN ('read_str_dict.visits', 'str_chunks.visits'))
    OR (phase_id = 'col.unique.fold' AND resource_id = 'refresh_refs.visits')) ORDER BY 1, 2;
DROP TABLE items, labels;
DROP EXTENSION pg_sift_test, pg_sift;
