-- sift.col_wbuf_ref: the record of a tuple that an aborted transaction or an aborted savepoint inserted is read while the dead tuple is still in the heap (its values are fetched, the
-- row is dropped as every row of an aborted inserter is), and after the prune made its line pointer dead (nothing to fetch). The answers are the heap's, before and after the promotion.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET check_function_bodies = off;
\ir test/common/sql/col/wbuf/ref_parity.sql

CREATE TABLE wbuf_ref (id int PRIMARY KEY, g int NOT NULL, v int, pad text) WITH (autovacuum_enabled = false);
CREATE INDEX wbuf_ref_ix ON wbuf_ref USING sift_col (id, g, v);
INSERT INTO wbuf_ref SELECT i, i % 10, i, 'x' FROM generate_series(1, 1000) i;

-- a transaction that rolls back, after its first row and after several statements of many rows
BEGIN;
INSERT INTO wbuf_ref VALUES (5001, 1, 1, 'r');
INSERT INTO wbuf_ref SELECT 5100 + i, i % 10, 50000 + i, 'r' FROM generate_series(1, 400) i;
INSERT INTO wbuf_ref SELECT 5600 + i, i % 10, 60000 + i, 'r' FROM generate_series(1, 400) i;
ROLLBACK;
SELECT same_as_heap() AS same_aborted;
SELECT sift.col_verify('wbuf_ref_ix', true);

-- a savepoint that rolls back inside a transaction that commits
BEGIN;
INSERT INTO wbuf_ref SELECT 2000 + i, i % 10, i, 'c' FROM generate_series(1, 100) i;
SAVEPOINT s;
INSERT INTO wbuf_ref SELECT 3000 + i, i % 10, 70000 + i, 's' FROM generate_series(1, 300) i;
ROLLBACK TO s;
INSERT INTO wbuf_ref SELECT 4000 + i, i % 10, 80000 + i, 'c' FROM generate_series(1, 100) i;
COMMIT;
SELECT same_as_heap() AS same_savepoint;
SELECT sift.col_verify('wbuf_ref_ix', true);

-- the dead tuples pruned, the index not vacuumed: no tuple behind the records of the aborted inserts
VACUUM (INDEX_CLEANUP off) wbuf_ref;
SELECT same_as_heap() AS same_pruned;
SELECT sift.col_verify('wbuf_ref_ix', true);
SELECT sift.col_promote('wbuf_ref_ix') >= 0 AS promoted;
SELECT sum(rows) AS promoted_rows FROM sift.col_segments('wbuf_ref_ix') WHERE kind = 'immutable';
SELECT same_as_heap() AS same_promoted;
SELECT sift.col_verify('wbuf_ref_ix', true);

DROP FUNCTION same_as_heap();
DROP FUNCTION answers();
DROP TABLE wbuf_ref;
DROP EXTENSION pg_sift CASCADE;
