CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.test_limits = 'compact_l0_max=2,compact_l0_fanout=2,compact_l1_max=3';
SET max_parallel_workers_per_gather = 0;
\pset format unaligned
CREATE TABLE samples (id bigint, v int, batch int);
CREATE INDEX samples_i ON samples USING sift_col (id, v, batch) WITH (key_order = 'id', track_changes = 'id');
SELECT sift._test_f2_split_many('samples_i', 1, NULL, 3, 1000);
CREATE TEMP TABLE levels (cycle int, part bigint, n0 int, n1 int);
DO $$
DECLARE p record;
BEGIN
    FOR b IN 1..12 LOOP
        INSERT INTO samples SELECT k * 1000 + b * 10 + i, i, b
        FROM generate_series(1, 8) i CROSS JOIN generate_series(0, 3) k ORDER BY i, k;
        COMMIT;
        FOR p IN SELECT * FROM sift._test_f2_partitions('samples_i') LOOP
            PERFORM sift._test_f2_slab_flush('samples_i', p.part_id, p.key_lo);
            COMMIT;
            IF b % 2 = 0 THEN
                PERFORM sift._test_f2_compact_step('samples_i', p.part_id, 1);
                COMMIT;
                INSERT INTO levels SELECT b, p.part_id, count(*) FILTER (WHERE level = 0), count(*) FILTER (WHERE level = 1)
                FROM sift._test_f2_parts('samples_i', p.part_id, p.key_lo);
            END IF;
        END LOOP;
    END LOOP;
END $$;

SELECT count(*) = 24 AND max(n0) = 0 AND min(n1) FILTER (WHERE cycle = 2) = 1 AS promoted,
       max(n1) <= 3 AS bounded FROM levels;
SET sift.backend_cache_kb = 0;
SET sift.backend_cache_kb = 32768;
BEGIN;
SET LOCAL sift.enable_scan = off;
UPDATE samples SET v = v + 1 WHERE id = 12;
SELECT count(*) FILTER (WHERE name = 'sift cache f2 part pin') AS parts,
       count(*) FILTER (WHERE name = 'sift cache f2 granule') AS granules
FROM pg_backend_memory_contexts;
ROLLBACK;

UPDATE samples SET v = v + 1 WHERE id % 1000 = 12;
SELECT sift._test_col_delta_remap_builds() IS NOT NULL;
UPDATE samples SET v = v + 1 WHERE id = 3012;
SELECT sift._test_col_delta_remap_builds();
CREATE EXTENSION dblink;
SELECT dblink_connect('writer', format('dbname=%L user=%L', current_database(), current_user)) AS connected \gset
SELECT dblink_exec('writer', 'SET sift.test_phase_gate = 7800') AS configured \gset
SELECT 7800 + sift._test_phase('SIFT_F2_GATE_LOCATE_PUBLISHED') AS gate \gset
SELECT pg_advisory_lock(:gate) IS NULL AS locked \gset
SELECT dblink_send_query('writer', 'UPDATE samples SET v = v + 1 WHERE id = 3012 RETURNING v') AS sent \gset
DO $$
BEGIN
    WHILE NOT EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory' AND NOT granted
        AND objid = 7800 + sift._test_phase('SIFT_F2_GATE_LOCATE_PUBLISHED')) LOOP
        IF dblink_is_busy('writer') = 0 THEN
            RAISE EXCEPTION 'writer missed publication gate';
        END IF;
    END LOOP;
END $$;
SELECT manifest_version AS before FROM sift._test_f2_meta('samples_i') \gset
UPDATE samples SET v = v + 1 WHERE id = 13;
SELECT sift._test_f2_scopes('samples_i', 0, 0) FROM generate_series(1, 16) \g /dev/null
SELECT manifest_version >= :before + 16 AS published FROM sift._test_f2_meta('samples_i');
SELECT pg_advisory_unlock(:gate);
SELECT v FROM dblink_get_result('writer') AS r(v int);
SELECT count(*) FROM dblink_get_result('writer') AS r(v int);
SELECT probes FROM dblink('writer', 'SELECT sift._test_col_delta_remap_builds()') AS r(probes bigint[]);
SELECT dblink_disconnect('writer');
DROP EXTENSION dblink;
SET sift.enable_scan = off;
CREATE TEMP TABLE expected AS TABLE samples;
RESET sift.enable_scan;
SET enable_seqscan = off;
WITH actual AS MATERIALIZED (SELECT * FROM samples WHERE id > 0)
SELECT count(*) AS differences FROM ((TABLE actual EXCEPT ALL TABLE expected)
    UNION ALL (TABLE expected EXCEPT ALL TABLE actual)) d;
SELECT count(*), sum(v) FROM samples WHERE id > 0;
DROP TABLE samples, levels, expected;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
