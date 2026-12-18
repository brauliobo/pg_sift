-- sift.col_wbuf_ref: a heap address that VACUUM freed is taken by a later tuple. The record of the first tuple was flagged dead by the vacuum of the index, so the reader never
-- fetches from the address for it, and the record of the new tuple (another xmin, the same TID) gets its own values: the answers are the heap's, before and after the promotion.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET check_function_bodies = off;
\ir test/common/sql/col/wbuf/ref_parity.sql

CREATE TABLE wbuf_ref (id int PRIMARY KEY, g int NOT NULL, v int, pad text) WITH (autovacuum_enabled = false);
CREATE INDEX wbuf_ref_ix ON wbuf_ref USING sift_col (id, g, v);
INSERT INTO wbuf_ref SELECT i, i % 10, i, 'x' FROM generate_series(1, 2000) i;
CREATE TEMP TABLE freed AS SELECT ctid AS tid FROM wbuf_ref WHERE id % 4 = 0;
DELETE FROM wbuf_ref WHERE id % 4 = 0;
VACUUM wbuf_ref;
SELECT same_as_heap() AS same_after_vacuum;

-- new tuples with other values at the freed addresses (the table is one run of pages, the free line pointers are taken first)
INSERT INTO wbuf_ref SELECT 5000 + i, (i * 7) % 10, 100000 + i, 'n' FROM generate_series(1, 500) i;
SELECT count(*) > 0 AS addresses_reused FROM wbuf_ref WHERE ctid IN (SELECT tid FROM freed);
SELECT same_as_heap() AS same_reused;
SELECT sift.col_verify('wbuf_ref_ix', true);
SELECT sift.col_promote('wbuf_ref_ix') >= 0 AS promoted;
SELECT same_as_heap() AS same_promoted;
SELECT sift.col_verify('wbuf_ref_ix', true);

-- the same address freed and taken again in the buffer that the promotion opened
DELETE FROM wbuf_ref WHERE id > 5000 AND id % 2 = 0;
VACUUM wbuf_ref;
INSERT INTO wbuf_ref SELECT 9000 + i, i % 10, 200000 + i, 'm' FROM generate_series(1, 300) i;
SELECT same_as_heap() AS same_reused_again;
SELECT sift.col_verify('wbuf_ref_ix', true);
SELECT sift.col_promote('wbuf_ref_ix') >= 0 AS promoted_again;
SELECT same_as_heap() AS same_promoted_again;
SELECT sift.col_verify('wbuf_ref_ix', true);

DROP FUNCTION same_as_heap();
DROP FUNCTION answers();
DROP TABLE wbuf_ref;
DROP EXTENSION pg_sift CASCADE;
