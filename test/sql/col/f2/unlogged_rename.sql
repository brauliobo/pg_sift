-- A column of an unlogged sift_col index whose leaves carry its name (a path of a jsonb column) is renamed: the init fork, which a crash resets the index from, names the schema
-- Block 0 names, and the index answers by the new name.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
CREATE FUNCTION pg_temp.init_fork_agrees(index regclass) RETURNS bool LANGUAGE C STRICT AS 'pg_sift', 'sift_test_f2_init_fork_hash_agrees';

CREATE UNLOGGED TABLE ulj (id int, doc jsonb);
INSERT INTO ulj SELECT i, jsonb_build_object('p', i % 50) FROM generate_series(1, 5000) i;
CREATE INDEX ulj_i ON ulj USING sift_col (id, doc) WITH (buckets = 'doc.p: [10, 30]');
SELECT pg_temp.init_fork_agrees('ulj_i') AS built;
ALTER TABLE ulj RENAME COLUMN doc TO body;
SELECT pg_temp.init_fork_agrees('ulj_i') AS renamed;
SELECT state FROM sift.status('ulj_i');
SET enable_seqscan = off;
SELECT count(*) FROM ulj WHERE (body->>'p')::int = 3;

DROP TABLE ulj;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
