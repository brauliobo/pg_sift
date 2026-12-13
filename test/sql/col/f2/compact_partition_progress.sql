\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION dblink;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=128,l0_slab_flush_rows=128';
CREATE TABLE readings (id int, value int, label text, a int, b int, c int, d int, e int)
    USING sift_table WITH (autovacuum_enabled = off);
SELECT sift.table_set_option('readings', 'key_order', 'id') IS NOT NULL,
       sift._test_f2_split('readings', 1, NULL, 20000) > 0;
INSERT INTO readings SELECT i, i, 'sample', 1, 2, 3, 4, 5 FROM generate_series(1, 16000) i;
VACUUM FREEZE readings;
INSERT INTO readings SELECT i, i, 'sample', 1, 2, 3, 4, 5 FROM generate_series(16001, 16256) i;
DO $$
BEGIN
    FOR j IN 0..7 LOOP
        INSERT INTO readings SELECT 20000 + 256*j + i, i, 'sample', 1, 2, 3, 4, 5
        FROM generate_series(1, 256) i;
        COMMIT;
    END LOOP;
END $$;
SELECT dblink_connect('reader', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('reader', 'BEGIN ISOLATION LEVEL REPEATABLE READ');
SELECT * FROM dblink('reader', 'SELECT count(*) FROM readings') AS t(n bigint);
UPDATE readings SET value = value + 1, label = md5(id::text) WHERE id <= 16000;
SELECT 'blocked', sift._test_f2_compact_step('readings', 1, 1);
SELECT 'later', nparts FROM sift._test_f2_partitions('readings') WHERE key_lo = 20000;
SELECT sift._test_f2_compact_step('readings', 0, 1) <> 'failed';
SELECT 'progress', nparts < 8 FROM sift._test_f2_partitions('readings') WHERE key_lo = 20000;
SELECT dblink_disconnect('reader');
VACUUM FREEZE readings;
SELECT count(*), sum(value) FROM readings;
DROP TABLE readings;
DROP EXTENSION dblink, pg_sift_test, pg_sift;
