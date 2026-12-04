-- The ungrouped float8 SUM and AVG of Sift Aggregate fold a batch whose values all fall in one bin of the exact sum at once: two values of 2^1023 in a batch overflow the plain sum of
-- the batch to Infinity, which no bin holds. Such a batch is folded value by value, and the statement raises the overflow PostgreSQL raises, as it did before for one such batch alone.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE fh (id int, x float8) WITH (autovacuum_enabled = false);
INSERT INTO fh SELECT g, CASE WHEN g % 4096 IN (1, 2) THEN power(2::float8, 1023) WHEN g % 4096 = 3 THEN -power(2::float8, 1023) ELSE 0 END FROM generate_series(1, 65536) g;
CREATE TABLE ft (LIKE fh) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO ft SELECT * FROM fh;
RESET client_min_messages;
-- a residual filter keeps the statement off the pre-aggregates of the parts: the batches are folded
EXPLAIN (COSTS OFF) SELECT sum(x) FROM ft WHERE x >= 0;
SELECT sum(x) FROM fh WHERE x >= 0;
SELECT sum(x) FROM ft WHERE x >= 0;
SELECT avg(x) FROM ft WHERE x >= 0;
-- one value of 2^1023 a batch, and its negation in the same batch: the exact sum is 0, as the heap's float8 sum also ends
SELECT sum(x) FROM fh WHERE id % 4096 <> 2;
SELECT sum(x) FROM ft WHERE id % 4096 <> 2;
DROP TABLE fh, ft;
