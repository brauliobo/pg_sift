\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE f8_ins (id int, f float8) WITH (autovacuum_enabled = false);
CREATE INDEX f8_ins_ix ON f8_ins USING sift_col (id, f);
INSERT INTO f8_ins SELECT i, ((i % 1000) / 10.0)::float8 FROM generate_series(1, 5000) i;

SELECT 'f8_part_compact', count(*) = 1 AND sum(bytes) < 4000 FROM sift.parts('f8_ins_ix');
SET enable_seqscan = off;
SELECT 'f8_order_kept', (array_agg(id))[1:10] = ARRAY[1,2,3,4,5,6,7,8,9,10] FROM f8_ins;
SELECT 'f8_exact', count(*) = 5000 AND round(sum(f)::numeric, 2) = 249750.00 FROM f8_ins;
SET enable_seqscan = on;

CREATE TABLE f4_ins (id int, f float4) WITH (autovacuum_enabled = false);
CREATE INDEX f4_ins_ix ON f4_ins USING sift_col (id, f);
INSERT INTO f4_ins SELECT i, ((i % 1000) / 10.0)::float4 FROM generate_series(1, 5000) i;

SELECT 'f4_part_compact', count(*) = 1 AND sum(bytes) < 4000 FROM sift.parts('f4_ins_ix');
SELECT 'valid', (SELECT count(*) FROM sift.check('f8_ins_ix')) = 0 AND (SELECT count(*) FROM sift.check('f4_ins_ix')) = 0;

DROP TABLE f8_ins, f4_ins;
DROP EXTENSION pg_sift;
