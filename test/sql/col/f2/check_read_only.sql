-- sift.check() in a READ ONLY transaction: the block ownership pass gives the pages of the metadata pool back to the free list before it counts the blocks, a write, so it checks
-- the owners of the blocks without counting leaks there (a NOTICE says so); the rest of the check runs, and a sound index has no problem in either kind of transaction.
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;

CREATE TABLE ro (id int, v int) WITH (autovacuum_enabled = off);
INSERT INTO ro SELECT g, g % 10 FROM generate_series(1, 5000) g;
CREATE INDEX ro_col ON ro USING sift_col (id, v);
INSERT INTO ro SELECT g, g % 10 FROM generate_series(5001, 5100) g;
DELETE FROM ro WHERE id % 50 = 0;

BEGIN TRANSACTION READ ONLY;
SELECT count(*) AS problems FROM sift.check('ro_col', true);
SELECT current_setting('transaction_read_only') AS read_only;
COMMIT;
SELECT count(*) AS problems FROM sift.check('ro_col', true);

DROP TABLE ro;
