-- MIN and MAX of a real measure over the scope summaries of the partitions of a partitioned table: the cubes of the partitions merge as floats, so a
-- negative minimum of one partition is below the negative values of the other (as integers, the bits of -10.0 are above those of -1.0).
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE fm_pairs (member_id int NOT NULL, key_id int NOT NULL, PRIMARY KEY (key_id, member_id)) WITH (autovacuum_enabled = false);
INSERT INTO fm_pairs SELECT m, 1 + m % 4 FROM generate_series(1, 40) m;
CREATE TABLE fm (id int NOT NULL, member_id int NOT NULL, at date NOT NULL, score real NOT NULL, weight float8 NOT NULL) PARTITION BY RANGE (id);
CREATE TABLE fm_1 PARTITION OF fm FOR VALUES FROM (0) TO (100000) WITH (autovacuum_enabled = false);
CREATE TABLE fm_2 PARTITION OF fm FOR VALUES FROM (100000) TO (200000) WITH (autovacuum_enabled = false);
INSERT INTO fm SELECT g, 1 + g % 40, DATE '2025-01-01' + g % 90, -1 - g % 3, -0.5 - g % 3 FROM generate_series(1, 3000) g;
INSERT INTO fm SELECT 100000 + g, 1 + g % 40, DATE '2025-01-01' + g % 90, -10 - g % 5, -20.25 - g % 5 FROM generate_series(1, 3000) g;
CREATE INDEX ON fm_1 USING sift_col (id, member_id, at, score, weight) WITH (scope = 'key_id: member_id -> fm_pairs(member_id, key_id)');
CREATE INDEX ON fm_2 USING sift_col (id, member_id, at, score, weight) WITH (scope = 'key_id: member_id -> fm_pairs(member_id, key_id)');
VACUUM ANALYZE fm, fm_pairs;

\set q 'SELECT p.key_id, date_trunc(''month'', f.at::timestamp) m, count(*), min(f.score), max(f.score), min(f.weight), max(f.weight) FROM fm f JOIN fm_pairs p ON p.member_id = f.member_id WHERE p.key_id IN (2, 3) GROUP BY 1, 2 ORDER BY 1, 2'
EXPLAIN (COSTS OFF) :q;
:q;
SET sift.enable_agg = off;
:q;
RESET sift.enable_agg;

DROP TABLE fm, fm_pairs;
