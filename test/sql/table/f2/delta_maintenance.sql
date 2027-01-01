\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET maintenance_work_mem = '1MB';
CREATE FUNCTION delta_work(regclass, boolean) RETURNS bigint
AS 'pg_sift', 'sift_test_delta_maintenance' LANGUAGE C STRICT;
CREATE TABLE items (id int PRIMARY KEY, v int, label text) USING sift_table;
CREATE INDEX items_v ON items(v);
INSERT INTO items SELECT i, i, 'x' FROM generate_series(1, 4000) i;
VACUUM FREEZE items;
SET sift.backend_cache_kb = 0;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
BEGIN;
UPDATE items SET v = v + 1 WHERE id <= 512;
COPY items FROM STDIN;
4001	4001	x
\.
SELECT sift._test_pend_del_reads() AS reads \gset
SELECT count(*), sum(id) FROM items WHERE id BETWEEN 1001 AND 1064;
SELECT sift._test_pend_del_reads() - :reads = 1 AS one_read;
SELECT count(*), sum(v) FROM items WHERE id BETWEEN 1 AND 512;
DELETE FROM items WHERE id = 1001;
SELECT count(*) FROM items WHERE id = 1001;
ROLLBACK;
RESET sift.backend_cache_kb;
RESET enable_seqscan;
RESET enable_bitmapscan;
UPDATE items SET label = repeat(md5(id::text), 10) WHERE id <= 600;
UPDATE items SET label = repeat(md5((-id)::text), 10) WHERE id <= 25;
SELECT delta_work('items', true) = 0 AS skip_small_saving;
SELECT count(*) FROM items WHERE label <> CASE WHEN id <= 25 THEN repeat(md5((-id)::text), 10)
    WHEN id <= 600 THEN repeat(md5(id::text), 10) ELSE 'x' END;
DO $$
DECLARE
    head bigint;
    detail text;
BEGIN
    IF delta_work('items', false) <= 0 THEN
        RAISE EXCEPTION 'expected a live delta trail';
    END IF;
    SELECT b INTO STRICT head FROM generate_series(0, pg_relation_size('items') / 8192 - 1) b,
        LATERAL sift._test_page('items', b) p WHERE p.type = 33 ORDER BY p.gen DESC, b DESC LIMIT 1;
    PERFORM sift._test_f2_poke_sealed('items', head, 24 + 12, head, 4);
    BEGIN
        PERFORM delta_work('items', false);
        RAISE EXCEPTION 'classification accepted a looping part list';
    EXCEPTION WHEN index_corrupted THEN
        GET STACKED DIAGNOSTICS detail = PG_EXCEPTION_DETAIL;
        IF detail NOT LIKE '%part list of partition % loops at block %' THEN
            RAISE;
        END IF;
    END;
END $$;
DROP TABLE items;
CREATE TABLE batch (id int PRIMARY KEY, label text) USING sift_table;
INSERT INTO batch SELECT i, 'x' FROM generate_series(1, 3200) i;
VACUUM FREEZE batch;
UPDATE batch SET label = repeat(md5(id::text), 24);
UPDATE batch SET label = repeat(md5((-id)::text), 24) WHERE id > 2820;
SELECT delta_work('batch', true) BETWEEN 1 AND 250 * 8192 AS bounded_replacement;
SELECT count(*), count(*) FILTER (WHERE label <> repeat(md5((CASE WHEN id > 2820 THEN -id ELSE id END)::text), 24))
FROM batch;
SELECT count(*) FROM sift.check('batch', true);
DROP TABLE batch;
CREATE TABLE sample (id int, v bigint) USING sift_table;
INSERT INTO sample SELECT i, i FROM generate_series(1, 36000) i;
VACUUM FREEZE sample;
UPDATE sample SET v = 0 WHERE id = 1;
CREATE TABLE pin (id int);
BEGIN;
INSERT INTO pin VALUES (1);
PREPARE TRANSACTION 'delta_maintenance_pin';
UPDATE sample SET v = -id;
SELECT delta_work('sample', false) BETWEEN 1 AND 1048576 AS bounded;
VACUUM sample;
SELECT count(*), count(*) FILTER (WHERE v <> -id) FROM sample;
ROLLBACK PREPARED 'delta_maintenance_pin';
VACUUM FREEZE sample;
SELECT count(*), count(*) FILTER (WHERE v <> -id) FROM sample;
SELECT count(*) FROM sift.check('sample', true);
SELECT count(*) = 2 AND min(backend_visits) > 0 AS visited FROM sift._test_phases()
WHERE phase_id = 'table.visibility.probe' AND unit = 'count' AND resource_id IN (
    'pd_pages.visits',
    'pd_next.visits');
SELECT count(*) = 9 AND min(backend_visits) > 0 AS visited FROM sift._test_phases()
WHERE phase_id = 'table.delta.maintenance' AND unit = 'count' AND resource_id IN (
    'col_delta_fold_gens.visits', 'carry_plan.visits',
    'fold_lower.visits',
    'fold_page.visits',
    'fold_split.visits',
    'fold_store_free.visits',
    'fold_store_new.visits',
    'fold_value.visits',
    'replace_segment.visits');
DROP FUNCTION delta_work(regclass, boolean);
DROP TABLE pin, sample;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
