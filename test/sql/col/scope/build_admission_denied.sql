-- A scope build whose first pair finds sift.max_server_memory_usage full (col/f2/scope/spool.c): the spool goes to its sort before it holds a row, its sorts
-- take the least memory a sort takes and spill to disk (the tracker peaks near 330 kB, 3.6 MB at a quarter of maintenance_work_mem), and the index builds and answers as PostgreSQL does.
-- Format 2 only: Format 1 reads the pairs from their btree and sorts none, and refuses the 8 entries a row of this scope.
CREATE EXTENSION pg_sift_test;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE pairs (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id));
INSERT INTO pairs SELECT e, g FROM generate_series(1, 2500) e, generate_series(0, 7) g;
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date timestamptz NOT NULL, val int NOT NULL);
INSERT INTO facts SELECT i, 1 + i % 64, timestamptz '2024-01-01 00:00:00+00' + (i % 90) * interval '1 day', i % 7 FROM generate_series(1, 1024) i;
VACUUM (ANALYZE) pairs, facts;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '64MB';
SELECT count(*) >= 0 AS reset FROM sift._test_mem_highwater(true);
SET client_min_messages = warning;
SELECT set_config('sift.max_server_memory_usage', ((sift._test_shm_total() + 1023) / 1024 + 32)::text, false) IS NOT NULL AS server_memory_full;
CREATE INDEX facts_idx ON facts USING sift_col (id, entity_id, event_date, val) WITH (key_order = 'id', scope = 'group_id: entity_id -> pairs(entity_id, group_id)');
RESET sift.max_server_memory_usage;
RESET client_min_messages;
SELECT peak < 512 * 1024 AS pairs_sort_at_floor FROM sift._test_mem_highwater() WHERE scope = 'scope pairs';
SELECT count(*) AS check_failures FROM sift.check('facts_idx', true);
SELECT count(*) AS diffs FROM (
	(SELECT p.group_id, count(*), sum(f.val) FROM facts f JOIN pairs p USING (entity_id) GROUP BY 1
	 EXCEPT ALL SELECT p.group_id, count(*), sum(f.val) FROM facts f JOIN pairs p ON p.entity_id = f.entity_id + 0 GROUP BY 1)
	UNION ALL
	(SELECT p.group_id, count(*), sum(f.val) FROM facts f JOIN pairs p ON p.entity_id = f.entity_id + 0 GROUP BY 1
	 EXCEPT ALL SELECT p.group_id, count(*), sum(f.val) FROM facts f JOIN pairs p USING (entity_id) GROUP BY 1)) d;
DROP TABLE facts, pairs;
DROP EXTENSION pg_sift_test;
