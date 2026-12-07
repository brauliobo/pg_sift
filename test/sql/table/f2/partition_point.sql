\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET enable_seqscan = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts (ref_id bigint PRIMARY KEY, value_num int) USING sift_table;
SELECT sift._test_f2_split_many('facts', 1, NULL, 127, 10) = 127 AS partitions_created;
CREATE PROCEDURE pg_temp.insert_facts() LANGUAGE plpgsql AS $$
BEGIN
	FOR i IN 0..127 LOOP
		INSERT INTO facts VALUES (i * 10 + 1, i);
		COMMIT;
	END LOOP;
END $$;
CALL pg_temp.insert_facts();

\c -
SET enable_seqscan = off;
SET max_parallel_workers_per_gather = 0;
CREATE FUNCTION pg_temp.point_buffers(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO plan;
	RETURN (plan #>> '{0,Plan,Shared Hit Blocks}')::bigint + (plan #>> '{0,Plan,Shared Read Blocks}')::bigint;
END $$;

SELECT value_num = 0 AS first_row FROM facts WHERE ref_id = 1;
SELECT pg_temp.point_buffers('SELECT value_num FROM facts WHERE ref_id = 1') < 48 AS first_point_buffers_bounded;
SELECT pg_temp.point_buffers('SELECT value_num FROM facts WHERE ref_id = 1271') < 175 AS last_point_buffers_bounded;
SELECT pg_current_wal_insert_lsn() AS wal_start \gset
UPDATE facts SET value_num = -1 WHERE ref_id = 1;
SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'wal_start') < 262144 AS update_wal_bounded;
SELECT count(*) FILTER (WHERE has_slab AND part_id <> 1) = 127 AS other_slabs_kept
FROM sift._test_f2_partitions('facts');
SELECT pg_temp.point_buffers('UPDATE facts SET value_num = -1 WHERE ref_id = 1') < 192 AS manifest_buffers_bounded;
SELECT value_num = -1 AS updated FROM facts WHERE ref_id = 1;
SELECT count(*) = 128 AND sum(value_num) = 8127 AS exact_rows FROM facts;

DROP TABLE facts;
DROP EXTENSION pg_sift_test, pg_sift;
