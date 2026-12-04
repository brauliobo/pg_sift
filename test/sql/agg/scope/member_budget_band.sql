-- sift.in_scope() over a key whose members just pass work_mem: the probe of the pairs gives up at work_mem * 1024 / 12 members (a Datum and a count each),
-- and the statement fails naming work_mem at the same count, also in the band of the 85 members whose bytes still round down to work_mem kB.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE mb_pairs (member_id int NOT NULL, key_id int NOT NULL, PRIMARY KEY (key_id, member_id)) WITH (autovacuum_enabled = false);
INSERT INTO mb_pairs SELECT m, 1 FROM generate_series(1, 5461) m;
INSERT INTO mb_pairs SELECT m, 2 FROM generate_series(1, 5462) m;
INSERT INTO mb_pairs SELECT m, 3 FROM generate_series(1, 5546) m;
CREATE TABLE mb (id int PRIMARY KEY, member_id int NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO mb SELECT g, 1 + g % 6000, g % 10 FROM generate_series(1, 30000) g;
CREATE INDEX mb_col ON mb USING sift_col (id, member_id, amount) WITH (scope = 'key_id: member_id -> mb_pairs(member_id, key_id)');
VACUUM ANALYZE mb, mb_pairs;

SET work_mem = '64kB';
EXPLAIN (COSTS OFF) SELECT count(*), sum(amount) FROM mb f WHERE sift.in_scope('mb_col'::regclass, 'key_id', f.member_id, 1);
SELECT count(*), sum(amount) FROM mb f WHERE sift.in_scope('mb_col'::regclass, 'key_id', f.member_id, 1);
SELECT count(*), sum(amount) FROM mb f WHERE sift.in_scope('mb_col'::regclass, 'key_id', f.member_id, 2);
SELECT count(*), sum(amount) FROM mb f WHERE sift.in_scope('mb_col'::regclass, 'key_id', f.member_id, 3);
RESET work_mem;
SELECT count(*), sum(amount) FROM mb f WHERE sift.in_scope('mb_col'::regclass, 'key_id', f.member_id, 3);

DROP TABLE mb, mb_pairs;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
